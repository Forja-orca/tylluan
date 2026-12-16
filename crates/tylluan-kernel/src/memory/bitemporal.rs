//! Memoria bitemporal + tumbas + abstención (oleada 1, bloque 1.6;
//! fila 5 de PROMESAS-A-PRODUCCION).
//!
//! - **Bitemporal**: cada escritura que cambia contenido o vigencia
//!   appende una versión en `node_history` con dos ejes: validez
//!   (`valid_from`/`valid_until`, cuándo era verdad en el mundo) y
//!   registro (`recorded_from`/`recorded_until`, cuándo lo supo Tylluan).
//!   El upsert deja de reescribir la historia: [`SilvaDB::memory_as_of`]
//!   responde «qué creíamos en T sobre lo válido en V».
//! - **Tumbas**: olvidar deja tumba (`node_tombstones`) con el hash del
//!   contenido. Lo olvidado no vuelve: reinsertar el mismo id —o el mismo
//!   contenido bajo otro id por un canal no operador— se rechaza en la
//!   misma transacción de escritura. Solo el operador puede revivir una
//!   tumba explícitamente. Fuga de tumbas en recall: 0 por construcción
//!   (el nodo se borra del índice y la reentrada está bloqueada).
//! - **Abstención**: la señal explícita vive en
//!   `select_evidence().abstain_for_effect` (bloque 1.5) y en el suelo de
//!   recall existente; aquí no se inventa un segundo umbral.
//!
//! Límites: el historial guarda versiones de contenido/vigencia, no de
//! metadatos/peso; las versiones anteriores a v33 no existen (la historia
//! empieza en la migración, no se fabrica pasado).

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::silva::SilvaDB;

/// Una versión histórica de un recuerdo (ambos ejes temporales).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryVersion {
    pub node_id: String,
    pub version: i64,
    pub content: String,
    pub content_hash: String,
    /// Validez en el mundo: `[valid_from, valid_until)`, None = abierto.
    pub valid_from: Option<i64>,
    pub valid_until: Option<i64>,
    /// Registro en Tylluan: `[recorded_from, recorded_until)`.
    pub recorded_from: i64,
    pub recorded_until: Option<i64>,
    pub authority: i64,
    pub origin: Option<String>,
}

impl SilvaDB {
    /// Olvido efectivo: borra el nodo (aunque esté protegido: es una
    /// orden explícita de olvido, no housekeeping) y deja tumba.
    /// Devuelve si había nodo que olvidar.
    ///
    /// Revisión F (1.6): olvidar también **purga `node_history`** — la
    /// historia guardaba el contenido íntegro de cada versión, así que
    /// «olvidado» seguía legible vía `memory_history`/`memory_as_of`.
    /// Cada hash de versión queda tombstoneado (id sintético
    /// `{id}#v{version}`) para que una versión antigua tampoco resucite
    /// bajo otro id; `operator_revive_tombstone` retira todas.
    pub async fn forget_memory(&self, id: &str, reason: &str) -> Result<bool> {
        let id_owned = id.to_string();
        let reason_owned = reason.to_string();
        let existed = tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let hash: Option<String> = conn
                .query_row(
                    "SELECT content_hash FROM nodes WHERE id = ?1",
                    params![id_owned],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()?
                .flatten();
            conn.execute(
                "INSERT OR REPLACE INTO node_tombstones (id, content_hash, reason, forgotten_at)
                 VALUES (?1, ?2, ?3, strftime('%s','now'))",
                params![id_owned, hash.clone().unwrap_or_default(), reason_owned],
            )?;
            // delete_node respeta `protected`; el olvido explícito no.
            conn.execute("UPDATE nodes SET protected = 0 WHERE id = ?1", params![id_owned])?;
            Ok::<bool, anyhow::Error>(hash.is_some())
        })?;
        let deleted = self.delete_node(id).await?;
        if deleted || !existed {
            // Purga de historia + tumba por hash de cada versión +
            // confirmaciones/linaje del id. Solo tras borrar (o si ya
            // no había nodo): si el borrado fallara con el nodo vivo,
            // la historia no se toca.
            let id_owned = id.to_string();
            let reason_owned = reason.to_string();
            tokio::task::block_in_place(|| {
                let mut conn = self.conn.blocking_lock();
                let tx = conn.transaction()?;
                let versions: Vec<(i64, String)> = {
                    let mut stmt = tx.prepare(
                        "SELECT version, content_hash FROM node_history WHERE node_id = ?1",
                    )?;
                    let rows = stmt.query_map(params![id_owned], |r| {
                        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                    })?;
                    rows.collect::<std::result::Result<Vec<_>, _>>()?
                };
                for (version, hash) in &versions {
                    if !hash.is_empty() {
                        tx.execute(
                            "INSERT OR REPLACE INTO node_tombstones
                             (id, content_hash, reason, forgotten_at)
                             VALUES (?1, ?2, ?3, strftime('%s','now'))",
                            params![
                                format!("{id_owned}#v{version}"),
                                hash,
                                reason_owned
                            ],
                        )?;
                    }
                }
                tx.execute(
                    "DELETE FROM node_history WHERE node_id = ?1",
                    params![id_owned],
                )?;
                tx.execute(
                    "DELETE FROM operator_confirmations WHERE node_id = ?1",
                    params![id_owned],
                )?;
                tx.execute(
                    "DELETE FROM node_lineage WHERE child_id = ?1 OR parent_id = ?1",
                    params![id_owned],
                )?;
                tx.commit()?;
                Ok::<(), anyhow::Error>(())
            })?;
        }
        Ok(deleted)
    }

    /// Única vuelta atrás de una tumba: decisión explícita del operador.
    /// No restaura el contenido (se borró); permite volver a escribirlo.
    pub async fn operator_revive_tombstone(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            // La tumba principal y las de cada versión purgada (`{id}#vN`).
            let escaped = id.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
            let n = conn.execute(
                "DELETE FROM node_tombstones WHERE id = ?1 OR id LIKE ?2 ESCAPE '\\'",
                params![id, format!("{escaped}#v%")],
            )?;
            Ok::<bool, anyhow::Error>(n > 0)
        })
    }

    pub async fn is_tombstoned(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let n: i64 = conn.query_row(
                "SELECT COUNT(*) FROM node_tombstones WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            Ok::<bool, anyhow::Error>(n > 0)
        })
    }

    /// Historia completa de un nodo, versión ascendente.
    pub async fn memory_history(&self, id: &str) -> Result<Vec<MemoryVersion>> {
        let id = id.to_string();
        tokio::task::block_in_place(|| {
            let conn = self.conn.blocking_lock();
            let mut stmt = conn.prepare(
                "SELECT node_id, version, content, content_hash, valid_from, valid_until,
                        recorded_from, recorded_until, authority, origin
                 FROM node_history WHERE node_id = ?1 ORDER BY version",
            )?;
            let rows = stmt.query_map(params![id], |r| {
                Ok(MemoryVersion {
                    node_id: r.get(0)?,
                    version: r.get(1)?,
                    content: r.get(2)?,
                    content_hash: r.get(3)?,
                    valid_from: r.get(4)?,
                    valid_until: r.get(5)?,
                    recorded_from: r.get(6)?,
                    recorded_until: r.get(7)?,
                    authority: r.get(8)?,
                    origin: r.get(9)?,
                })
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            Ok::<Vec<MemoryVersion>, anyhow::Error>(out)
        })
    }

    /// «Qué creíamos en `recorded_at` sobre lo válido en `valid_at`»:
    /// la versión cuyo intervalo de validez cubre `valid_at` y cuyo
    /// intervalo de registro cubre `recorded_at`. Sin versión ⇒ None
    /// (abstención honesta, no se inventa pasado).
    pub async fn memory_as_of(
        &self,
        id: &str,
        valid_at: i64,
        recorded_at: i64,
    ) -> Result<Option<MemoryVersion>> {
        let history = self.memory_history(id).await?;
        // La versión vigente para (valid_at, recorded_at) es la última
        // registrada hasta recorded_at cuyo intervalo de validez cubre
        // valid_at. recorded_until NO filtra: que v2 se registrara después
        // no borra lo que creíamos sobre el pasado válido de v1; y si una
        // corrección reescribe el mismo intervalo, gana la versión mayor
        // registrada hasta recorded_at (orden inverso del historial).
        Ok(history.into_iter().rev().find(|v| {
            v.valid_from.map(|f| f <= valid_at).unwrap_or(true)
                && v.valid_until.map(|u| valid_at < u).unwrap_or(true)
                && v.recorded_from <= recorded_at
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::silva::NodeWriteOptions;

    async fn db() -> SilvaDB {
        SilvaDB::in_memory().await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bitemporal_que_era_verdad_y_cuando_lo_supimos() {
        let db = db().await;
        // v1: la llave estaba en el cajón, válido [100, 200).
        db.upsert_node_with_validity(
            "llave",
            "note",
            "la llave está en el cajón",
            "{}",
            NodeWriteOptions::new("agent_generated").valid_from(Some(100)).valid_until(Some(200)),
        )
        .await
        .unwrap();
        // v2: se mudó al gancho, válido [200, ∞). La historia no se reescribe.
        db.upsert_node_with_validity(
            "llave",
            "note",
            "la llave está en el gancho",
            "{}",
            NodeWriteOptions::new("agent_generated").valid_from(Some(200)),
        )
        .await
        .unwrap();
        let history = db.memory_history("llave").await.unwrap();
        assert_eq!(history.len(), 2, "dos versiones, ninguna reescrita");
        assert_eq!(history[0].content, "la llave está en el cajón");
        assert!(history[0].recorded_until.is_some(), "v1 cerrada al registrar v2");
        assert!(history[1].recorded_until.is_none());
        // Eje validez con conocimiento actual.
        let en_150 = db.memory_as_of("llave", 150, i64::MAX).await.unwrap().unwrap();
        assert_eq!(en_150.content, "la llave está en el cajón");
        let en_250 = db.memory_as_of("llave", 250, i64::MAX).await.unwrap().unwrap();
        assert_eq!(en_250.content, "la llave está en el gancho");
        // Eje registro: antes de registrar v2, sobre lo válido en 250 no
        // sabíamos nada (v1 no cubre 250 y v2 aún no existía) ⇒ abstención.
        let antes_de_v2 = history[1].recorded_from - 1;
        assert!(db.memory_as_of("llave", 250, antes_de_v2).await.unwrap().is_none());
        // Reescribir lo mismo no crea versión nueva.
        db.upsert_node_with_validity(
            "llave",
            "note",
            "la llave está en el gancho",
            "{}",
            NodeWriteOptions::new("agent_generated").valid_from(Some(200)),
        )
        .await
        .unwrap();
        assert_eq!(db.memory_history("llave").await.unwrap().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tumba_nunca_vuelve_fuga_cero() {
        let db = db().await;
        db.upsert_node("secreto", "note", "el código del portal es 1234", "{}").await.unwrap();
        assert!(db.forget_memory("secreto", "petición del operador").await.unwrap());
        assert!(db.is_tombstoned("secreto").await.unwrap());
        assert!(db.get_node("secreto").await.unwrap().is_none());
        // Fuga en recall: 0.
        let hits = db.search("código portal", 10, None).await.unwrap();
        assert!(hits.iter().all(|n| n.id != "secreto"));
        // Mismo id: rechazado. Mismo contenido bajo otro id (agente): rechazado.
        assert!(db.upsert_node("secreto", "note", "otra cosa", "{}").await.is_err());
        assert!(
            db.upsert_node_with_provenance("copia", "note", "el código del portal es 1234", "{}", "agent_generated")
                .await
                .is_err(),
            "el contenido olvidado no resucita con otro id"
        );
        // Solo el operador revive la tumba, y entonces sí se puede escribir.
        assert!(db.operator_revive_tombstone("secreto").await.unwrap());
        db.upsert_node("secreto", "note", "el código del portal es 1234", "{}").await.unwrap();
        assert!(db.get_node("secreto").await.unwrap().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn olvidar_purga_la_historia_y_tumba_cada_version() {
        let db = db().await;
        db.upsert_node("secreto", "note", "el código viejo es 1111", "{}").await.unwrap();
        db.upsert_node("secreto", "note", "el código nuevo es 2222", "{}").await.unwrap();
        assert_eq!(db.memory_history("secreto").await.unwrap().len(), 2);
        assert!(db.forget_memory("secreto", "petición del operador").await.unwrap());
        // Historia purgada: ni memory_history ni memory_as_of lo leen.
        assert!(db.memory_history("secreto").await.unwrap().is_empty());
        assert!(db.memory_as_of("secreto", i64::MAX - 1, i64::MAX).await.unwrap().is_none());
        // La versión ANTIGUA tampoco resucita bajo otro id.
        assert!(
            db.upsert_node_with_provenance(
                "copia-vieja", "note", "el código viejo es 1111", "{}", "agent_generated",
            )
            .await
            .is_err(),
            "el hash de la v1 purgada sigue tombstoneado"
        );
        // Revive del operador retira tumba principal y de versiones.
        assert!(db.operator_revive_tombstone("secreto").await.unwrap());
        db.upsert_node("copia-vieja", "note", "el código viejo es 1111", "{}").await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn update_node_content_versiona_y_respeta_tumba() {
        let db = db().await;
        db.upsert_node("fusion", "note", "estado: x=1", "{}").await.unwrap();
        db.update_node_content("fusion", "estado: x=1\n\n[actualización] y=2")
            .await
            .unwrap();
        let history = db.memory_history("fusion").await.unwrap();
        assert_eq!(history.len(), 2, "la fusión deja versión bitemporal");
        assert_eq!(history[0].content, "estado: x=1");
        assert!(history[0].recorded_until.is_some());
        assert!(history[1].content.contains("y=2"));
        // Contenido olvidado no entra por update_node_content.
        db.upsert_node("secreto", "note", "clave secreta 9999", "{}").await.unwrap();
        assert!(db.forget_memory("secreto", "operador").await.unwrap());
        assert!(
            db.update_node_content("fusion", "clave secreta 9999").await.is_err(),
            "la tumba bloquea también la puerta de fusión"
        );
        assert_eq!(
            db.get_node("fusion").await.unwrap().unwrap().content,
            "estado: x=1\n\n[actualización] y=2",
            "el contenido no cambió tras el rechazo"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn delete_interno_no_es_olvido() {
        // delete_node es housekeeping interno (poda, fusión): no deja
        // tumba y el id puede volver. La tumba es solo del olvido
        // explícito (forget_memory), que es la promesa al operador.
        let db = db().await;
        db.upsert_node("n1", "note", "borrable", "{}").await.unwrap();
        assert!(db.delete_node("n1").await.unwrap());
        assert!(!db.is_tombstoned("n1").await.unwrap());
        db.upsert_node("n1", "note", "de vuelta", "{}").await.unwrap();
    }
}
