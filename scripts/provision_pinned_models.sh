#!/usr/bin/env bash
# Oleada 2 (bloques 2 y 8): provisiona los modelos locales fijados por hash.
#
# Esta es la ÚNICA vía de descarga de estos modelos: el instalador, cuando el
# operador lo pide. El kernel nunca descarga en runtime (allow_hf_download
# no le afecta a estos artefactos) y verifica el SHA-256 antes de cargar.
# Revisión y hash fijados: si HuggingFace sirve otra cosa, esto falla y no
# deja nada a medias en models/pinned/.
#
# Uso:
#   bash scripts/provision_pinned_models.sh            # e5-small int8 + mmarco int8
#   bash scripts/provision_pinned_models.sh e5 mmarco para protectai
#   TYLLUAN_MODELS_DIR=/ruta/models bash scripts/provision_pinned_models.sh
#
# Licencias: e5-small MIT; paraphrase-multilingual-MiniLM Apache-2.0;
# mmarco-mMiniLMv2 Apache-2.0; ProtectAI DeBERTa Apache-2.0 (739 MB fp32,
# solo si lo pides: el clasificador viene apagado por defecto).

set -euo pipefail

MODELS_DIR="${TYLLUAN_MODELS_DIR:-models}"
PINNED_DIR="$MODELS_DIR/pinned"

# id|repo|revision|onnx_en_repo|onnx_local|sha256_onnx|sha256_tokenizer
E5="multilingual-e5-small-int8|intfloat/multilingual-e5-small|614241f622f53c4eeff9890bdc4f31cfecc418b3|onnx/model_qint8_avx512_vnni.onnx|model_int8.onnx|dd476dd0c2514e9b9be83aeb3853fac0763e0bdf4a71645407587d77c48a2d88|0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39"
PARA="paraphrase-multilingual-minilm-int8|sentence-transformers/paraphrase-multilingual-MiniLM-L12-v2|e8f8c211226b894fcb81acc59f3b34ba3efd5f42|onnx/model_quint8_avx2.onnx|model_int8.onnx|98a01d88b7de996cdea58c32ca71208c09968d143798814b2ea09d3439dc334f|2c3387be76557bd40970cec13153b3bbf80407865484b209e655e5e4729076b8"
MMARCO="mmarco-mminilmv2-int8|cross-encoder/mmarco-mMiniLMv2-L12-H384-v1|1427fd652930e4ba29e8149678df786c240d8825|onnx/model_quint8_avx2.onnx|model_int8.onnx|6c2513767fb63d008a4377bef7a7a3555433d9436342bb53e35a3a72ffc52d4b|62c24cdc13d4c9952d63718d6c9fa4c287974249e16b7ade6d5a85e7bbb75626"
PROTECTAI="protectai-deberta-prompt-injection-v2|protectai/deberta-v3-base-prompt-injection-v2|90c9989b1a342275dd0d1a95aad283c04e075671|onnx/model.onnx|model.onnx|f0ea7f239f765aedbde7c9e163a7cb38a79c5b8853d3f76db5152172047b228c|f0a66ad0d735d8dca9ecac4ff50fcdef4bb6adbadd2941a926844844d2c2059b"

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

provision() {
  local spec="$1"
  IFS='|' read -r id repo revision onnx_repo onnx_local sha_onnx sha_tok <<<"$spec"
  local dest="$PINNED_DIR/$id"
  if [ -f "$dest/$onnx_local" ] && [ "$(sha256_of "$dest/$onnx_local")" = "$sha_onnx" ] \
     && [ -f "$dest/tokenizer.json" ] && [ "$(sha256_of "$dest/tokenizer.json")" = "$sha_tok" ]; then
    echo "✓ $id ya provisionado y verificado en $dest"
    return 0
  fi
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' RETURN
  local base="https://huggingface.co/$repo/resolve/$revision"
  echo "↓ $id ($repo @ $revision)"
  curl -fL --retry 3 -o "$tmp/$onnx_local" "$base/$onnx_repo"
  for f in tokenizer.json config.json special_tokens_map.json tokenizer_config.json; do
    curl -fL --retry 3 -o "$tmp/$f" "$base/$f"
  done
  local got_onnx got_tok
  got_onnx="$(sha256_of "$tmp/$onnx_local")"
  got_tok="$(sha256_of "$tmp/tokenizer.json")"
  if [ "$got_onnx" != "$sha_onnx" ] || [ "$got_tok" != "$sha_tok" ]; then
    echo "✗ $id: SHA-256 no coincide (onnx $got_onnx, tokenizer $got_tok). No se instala nada." >&2
    return 1
  fi
  mkdir -p "$dest"
  mv "$tmp/$onnx_local" "$tmp/tokenizer.json" "$tmp/config.json" \
     "$tmp/special_tokens_map.json" "$tmp/tokenizer_config.json" "$dest/"
  echo "✓ $id provisionado y verificado en $dest"
}

if [ "$#" -eq 0 ]; then
  set -- e5 mmarco
fi
for what in "$@"; do
  case "$what" in
    e5) provision "$E5" ;;
    para|paraphrase) provision "$PARA" ;;
    mmarco) provision "$MMARCO" ;;
    protectai) provision "$PROTECTAI" ;;
    *) echo "modelo desconocido: $what (e5|para|mmarco|protectai)" >&2; exit 2 ;;
  esac
done
echo "Listo. El kernel los carga desde $PINNED_DIR sin descargar nada."
