import { useEffect, useRef, type KeyboardEvent, type ReactNode } from "react";
import { ArrowUp, Loader2 } from "lucide-react";

interface Props {
  value: string;
  onChange: (v: string) => void;
  onSubmit: () => void;
  disabled?: boolean;
  busy?: boolean;
  placeholder?: string;
  /** Small controls shown next to the hint (e.g. the runtime-log toggle). */
  accessory?: ReactNode;
}

/**
 * Chat input. `Enter` sends, `Shift+Enter` inserts a newline, and nothing is
 * sent while a Japanese IME composition is in progress (`isComposing` /
 * keyCode 229 — Safari/WebKit fires keydown for the confirming Enter).
 */
export default function Composer({ value, onChange, onSubmit, disabled, busy, placeholder, accessory }: Props) {
  const ref = useRef<HTMLTextAreaElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(el.scrollHeight, 220)}px`;
  }, [value]);

  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key !== "Enter") return;
    const native = e.nativeEvent as globalThis.KeyboardEvent;
    if (native.isComposing || native.keyCode === 229) return;
    if (e.shiftKey) return;
    e.preventDefault();
    if (!disabled && !busy && value.trim()) onSubmit();
  }

  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        if (!disabled && !busy && value.trim()) onSubmit();
      }}
    >
      <textarea
        ref={ref}
        rows={1}
        aria-label="俯瞰エージェントへのメッセージ"
        placeholder={placeholder}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        disabled={disabled}
      />
      <div className="composer-foot">
        <div className="composer-left">
          {accessory}
          <span className="composer-hint">Enter で送信 / Shift + Enter で改行</span>
        </div>
        <button type="submit" className="send-btn" aria-label="送信" disabled={disabled || busy || !value.trim()}>
          {busy ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <ArrowUp size={16} aria-hidden="true" />}
        </button>
      </div>
    </form>
  );
}
