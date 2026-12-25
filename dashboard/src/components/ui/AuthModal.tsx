import React, { useState, useEffect, useRef } from 'react';
import { Key, X, Check, ShieldAlert, Eye, EyeOff, Clipboard } from 'lucide-react';

const FOCUSABLE_SELECTOR =
  'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

interface AuthModalProps {
  isOpen: boolean;
  onClose: () => void;
  onSave: (token: string) => void;
  /** Emparejamiento por codigo de la consola del kernel (sin manejar el token maestro). */
  onPair?: (code: string) => void;
  initialToken?: string;
}

export function AuthModal({
  isOpen,
  onClose,
  onSave,
  onPair,
  initialToken = '',
}: AuthModalProps) {
  const [tokenInput, setTokenInput] = useState('');
  const [codeInput, setCodeInput] = useState('');
  const [codeError, setCodeError] = useState<string | null>(null);
  const [showToken, setShowToken] = useState(false);
  const [copiedToken, setCopiedToken] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialogRef = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const previousFocusRef = useRef<HTMLElement | null>(null);
  const wasOpenRef = useRef(false);

  useEffect(() => {
    if (isOpen && !wasOpenRef.current) {
      previousFocusRef.current = document.activeElement as HTMLElement | null;
      wasOpenRef.current = true;
      inputRef.current?.focus();
    } else if (!isOpen && wasOpenRef.current) {
      wasOpenRef.current = false;
      const prev = previousFocusRef.current;
      previousFocusRef.current = null;
      if (prev && typeof prev.focus === 'function' && document.contains(prev)) {
        prev.focus();
      }
    }
  }, [isOpen]);

  useEffect(() => {
    if (isOpen) {
      // Sin token guardado que precargar: el maestro no vive en el
      // navegador (cookie HttpOnly de sesion).
      setTokenInput(initialToken);
      setCodeInput('');
      setCodeError(null);
      setCopiedToken(false);
      setError(null);
    }
  }, [isOpen, initialToken]);

  useEffect(() => {
    if (!isOpen) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        onClose();
        return;
      }
      if (e.key === 'Tab') {
        const container = dialogRef.current;
        if (!container) return;
        const focusables = Array.from(
          container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)
        ).filter((el) => !el.hasAttribute('disabled') && el.tabIndex !== -1);
        if (focusables.length === 0) {
          e.preventDefault();
          return;
        }
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        const active = document.activeElement as HTMLElement | null;
        if (e.shiftKey) {
          if (active === first || !container.contains(active)) {
            e.preventDefault();
            last.focus();
          }
        } else if (active === last || !container.contains(active)) {
          e.preventDefault();
          first.focus();
        }
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isOpen, onClose]);

  if (!isOpen) return null;

  const handleSave = (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const trimmed = tokenInput.trim();
    if (!trimmed) {
      setError('Por favor, introduce un token válido.');
      return;
    }
    setError(null);
    onSave(trimmed);
  };

  const handlePair = (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const code = codeInput.trim().toUpperCase();
    if (code.length !== 8) {
      setCodeError('El código tiene 8 letras y números.');
      return;
    }
    setCodeError(null);
    onPair?.(code);
  };

  const handlePasteClipboard = async () => {
    try {
      if (navigator.clipboard && navigator.clipboard.readText) {
        const text = await navigator.clipboard.readText();
        if (text) {
          setTokenInput(text.trim());
          setError(null);
        }
      }
    } catch {
      // Clipboard access denied or unsupported
    }
  };

  const handleCopyToken = async () => {
    const trimmed = tokenInput.trim();
    if (!trimmed) return;
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(trimmed);
        setCopiedToken(true);
        setTimeout(() => setCopiedToken(false), 2000);
      }
    } catch {
      // Clipboard access denied or unsupported
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby="auth-modal-title"
      className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-slate-950/85 animate-in fade-in duration-200"
    >
      <div
        ref={dialogRef}
        className="relative w-full max-w-lg bg-slate-900 border border-slate-800 rounded shadow-none overflow-hidden p-6 space-y-5"
      >
        <button
          onClick={onClose}
          aria-label="Cerrar modal de autenticación"
          className="absolute top-4 right-4 text-slate-400 hover:text-slate-200 transition-colors p-1 rounded hover:bg-slate-800"
        >
          <X className="w-4 h-4" />
        </button>

        <div className="flex items-start gap-4">
          <div className="p-3 rounded border text-amber-400 bg-amber-500/10 border-amber-500/20 shrink-0">
            <Key className="w-6 h-6" />
          </div>
          <div className="space-y-1">
            <h2 id="auth-modal-title" className="text-lg font-semibold text-slate-100 flex items-center gap-2">
              Autenticación Requerida
            </h2>
            <p className="text-xs text-slate-400 leading-relaxed">
              El kernel de Tylluan Nexus está protegido por token Bearer en modo producción.
              Introduce el token generado en <code className="text-amber-300 font-mono text-[11px] bg-slate-800 px-1 py-0.5 rounded">.tylluan-token</code> para autorizar las solicitudes.
            </p>
          </div>
        </div>

        <form onSubmit={handleSave} className="space-y-4">
          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <label htmlFor="bearer-token-input" className="text-xs font-medium text-slate-300">
                Bearer Token
              </label>
              <div className="flex items-center gap-3">
                {tokenInput.trim().length > 0 ? (
                  <button
                    type="button"
                    onClick={handleCopyToken}
                    aria-label="Copiar token al portapapeles"
                    className="text-[11px] text-emerald-400 hover:text-emerald-300 flex items-center gap-1 transition-colors cursor-pointer"
                  >
                    <Check className="w-3 h-3" aria-hidden="true" />
                    {copiedToken ? 'Copiado' : 'Copiar token'}
                  </button>
                ) : (
                  <span className="text-[11px] text-slate-400">
                    Sin token guardado en este navegador
                  </span>
                )}
                <button
                  type="button"
                  onClick={handlePasteClipboard}
                  className="text-[11px] text-teal-400 hover:text-teal-300 flex items-center gap-1 transition-colors cursor-pointer"
                >
                  <Clipboard className="w-3 h-3" aria-hidden="true" />
                  Pegar portapapeles
                </button>
              </div>
            </div>

            <div className="relative">
              <input
                ref={inputRef}
                id="bearer-token-input"
                type={showToken ? 'text' : 'password'}
                value={tokenInput}
                onChange={(e) => {
                  setTokenInput(e.target.value);
                  if (error) setError(null);
                }}
                placeholder="Pega aquí el contenido de .tylluan-token..."
                className="w-full bg-slate-950 border border-slate-700 focus:border-amber-500 focus:ring-1 focus:ring-amber-500 rounded px-3 py-2.5 pr-10 text-xs font-mono text-slate-200 placeholder-slate-600 outline-none transition-colors"
                autoComplete="off"
                spellCheck={false}
              />
              <button
                type="button"
                onClick={() => setShowToken(!showToken)}
                className="absolute right-2.5 top-1/2 -translate-y-1/2 text-slate-500 hover:text-slate-300 p-1"
                aria-label={showToken ? 'Ocultar token' : 'Mostrar token'}
              >
                {showToken ? <EyeOff className="w-3.5 h-3.5" /> : <Eye className="w-3.5 h-3.5" />}
              </button>
            </div>

            {error && (
              <p className="text-xs text-rose-400 flex items-center gap-1.5 pt-1">
                <ShieldAlert className="w-3.5 h-3.5" />
                {error}
              </p>
            )}
          </div>

          <div className="bg-slate-950/60 border border-slate-800/80 rounded p-3 text-[11px] text-slate-400 space-y-1">
            <p className="flex items-center gap-1 text-slate-300 font-medium">
              <span>📍</span> Ubicación del token en el sistema
            </p>
            <p className="font-mono text-slate-500 text-[11px]">
              En la raíz del proyecto Tylluan: <span className="text-slate-300">.tylluan-token</span>
            </p>
            <p className="text-[11px] text-slate-500">
              El token se presenta una vez para abrir sesión y no se guarda en el navegador: el kernel emite una cookie HttpOnly que el JavaScript no puede leer.
            </p>
          </div>

          <div className="flex items-center justify-end gap-3 pt-2">
            <button
              type="button"
              onClick={onClose}
              className="px-4 py-2 text-xs font-medium text-slate-400 hover:text-slate-200 hover:bg-slate-800 rounded transition-colors"
            >
              Cancelar
            </button>
            <button
              type="submit"
              className="px-4 py-2 text-xs font-medium bg-amber-700 hover:bg-amber-600 text-white rounded flex items-center gap-1.5 transition-colors"
            >
              <Check className="w-3.5 h-3.5" />
              Guardar y Conectar
            </button>
          </div>
        </form>

        {onPair && (
          <form
            onSubmit={handlePair}
            aria-label="Emparejar con el código de la consola"
            className="border-t border-slate-800 pt-4 space-y-2"
          >
            <label htmlFor="pairing-code-input" className="text-xs font-medium text-slate-300">
              ¿No tienes el token? Usa el código de la consola
            </label>
            <p className="text-[11px] text-slate-500">
              En la ventana «Tylluan produccion» el kernel muestra un código de 8 letras y números
              que caduca a los 5 minutos. Escríbelo aquí: no hace falta el token.
            </p>
            <div className="flex items-center gap-2">
              <input
                id="pairing-code-input"
                type="text"
                value={codeInput}
                maxLength={8}
                onChange={(e) => {
                  setCodeInput(e.target.value.toUpperCase());
                  if (codeError) setCodeError(null);
                }}
                placeholder="ABCD2345"
                className="w-40 bg-slate-950 border border-slate-700 focus:border-amber-500 focus:ring-1 focus:ring-amber-500 rounded px-3 py-2 text-sm font-mono tracking-widest text-slate-100 placeholder:text-slate-600 outline-none"
                autoComplete="off"
                spellCheck={false}
              />
              <button
                type="submit"
                className="px-4 py-2 text-xs font-medium bg-teal-700 hover:bg-teal-600 text-white rounded flex items-center gap-1.5 transition-colors"
              >
                <Check className="w-3.5 h-3.5" />
                Emparejar
              </button>
            </div>
            {codeError && (
              <p className="text-xs text-rose-400 flex items-center gap-1.5">
                <ShieldAlert className="w-3.5 h-3.5" />
                {codeError}
              </p>
            )}
          </form>
        )}
      </div>
    </div>
  );
}
