import { useEffect, useRef, useState, type ClipboardEvent, type DragEvent, type KeyboardEvent, type ReactNode } from "react";
import { ArrowUp, FileText, Loader2, Paperclip, X } from "lucide-react";
import { formatFileSize, type PendingAttachment } from "./attachmentFormat";

interface Props {
  value: string;
  onChange: (v: string) => void;
  onSubmit: () => void;
  disabled?: boolean;
  busy?: boolean;
  placeholder?: string;
  /** Small controls shown next to the hint (e.g. the runtime-log toggle). */
  accessory?: ReactNode;
  /** Pending screenshots / files attached to the next message. */
  attachments?: PendingAttachment[];
  /** Invoked when the user pastes, drops, or picks one or more files. */
  onAttachFiles?: (files: File[]) => void;
  /** Native macOS clipboard fallback when WebView clipboardData has neither text nor files. */
  onPasteEmptyClipboard?: () => void;
  onRemoveAttachment?: (id: string) => void;
  attaching?: boolean;
}

/**
 * Chat input. `Enter` sends, `Shift+Enter` inserts a newline, and nothing is
 * sent while a Japanese IME composition is in progress (`isComposing` /
 * keyCode 229 — Safari/WebKit fires keydown for the confirming Enter).
 * Supports screenshot clipboard paste (`Cmd+V`), drag & drop, and file picking.
 */
export default function Composer({
  value,
  onChange,
  onSubmit,
  disabled,
  busy,
  placeholder,
  accessory,
  attachments = [],
  onAttachFiles,
  onPasteEmptyClipboard,
  onRemoveAttachment,
  attaching = false,
}: Props) {
  const ref = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const dragDepthRef = useRef(0);
  const [dragOver, setDragOver] = useState(false);

  const canSend = !disabled && !busy && !attaching && (Boolean(value.trim()) || attachments.length > 0);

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
    if (canSend) onSubmit();
  }

  function handlePaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    if (!onAttachFiles && !onPasteEmptyClipboard) return;
    const dt = e.clipboardData;
    if (!dt) return;
    const picked: File[] = [];
    if (dt.items && dt.items.length > 0) {
      for (const item of Array.from(dt.items)) {
        if (item.kind === "file") {
          const f = item.getAsFile();
          if (f) picked.push(f);
        }
      }
    }
    if (picked.length === 0 && dt.files && dt.files.length > 0) {
      picked.push(...Array.from(dt.files));
    }
    if (picked.length > 0 && onAttachFiles) {
      e.preventDefault();
      onAttachFiles(picked);
      return;
    }
    // macOS WKWebView sometimes hides Finder file copies or TIFF screenshots from clipboardData.
    const plain = dt.getData("text/plain");
    if (!plain && onPasteEmptyClipboard) {
      onPasteEmptyClipboard();
    }
  }

  function handleDragEnter(e: DragEvent<HTMLFormElement>) {
    if (!onAttachFiles) return;
    e.preventDefault();
    dragDepthRef.current += 1;
    setDragOver(true);
  }

  function handleDragOver(e: DragEvent<HTMLFormElement>) {
    if (!onAttachFiles) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
  }

  function handleDragLeave(e: DragEvent<HTMLFormElement>) {
    if (!onAttachFiles) return;
    e.preventDefault();
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setDragOver(false);
  }

  function handleDrop(e: DragEvent<HTMLFormElement>) {
    if (!onAttachFiles) return;
    e.preventDefault();
    dragDepthRef.current = 0;
    setDragOver(false);
    const files = Array.from(e.dataTransfer.files ?? []);
    if (files.length > 0) onAttachFiles(files);
  }

  return (
    <form
      className={`composer${dragOver ? " is-drag-over" : ""}`}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
      onSubmit={(e) => {
        e.preventDefault();
        if (canSend) onSubmit();
      }}
    >
      {dragOver && (
        <div className="composer-drop-hint" aria-hidden="true">
          ここにドロップしてスクリーンショット・ファイルを添付
        </div>
      )}

      {attachments.length > 0 && (
        <ul className="composer-attachments" aria-label="添付予定のファイル" data-testid="composer-attachments">
          {attachments.map((item) => (
            <li key={item.ref.id} className="composer-att-chip" data-testid="composer-attachment-chip">
              {item.ref.is_image && item.previewUrl ? (
                <img src={item.previewUrl} alt={item.ref.name} className="composer-att-thumb" />
              ) : (
                <span className="composer-att-icon" aria-hidden="true">
                  <FileText size={16} />
                </span>
              )}
              <div className="composer-att-meta">
                <span className="composer-att-name truncate" title={item.ref.name}>
                  {item.ref.name}
                </span>
                <span className="composer-att-size">{formatFileSize(item.ref.size_bytes)}</span>
              </div>
              {onRemoveAttachment && (
                <button
                  type="button"
                  className="composer-att-remove"
                  aria-label={`${item.ref.name} の添付を取り消す`}
                  onClick={() => onRemoveAttachment(item.ref.id)}
                  disabled={busy}
                >
                  <X size={12} aria-hidden="true" />
                </button>
              )}
            </li>
          ))}
        </ul>
      )}

      <textarea
        ref={ref}
        rows={1}
        aria-label="俯瞰エージェントへのメッセージ"
        placeholder={placeholder}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        onKeyDown={onKeyDown}
        onPaste={handlePaste}
        disabled={disabled}
      />

      {onAttachFiles && (
        <input
          ref={fileInputRef}
          type="file"
          multiple
          hidden
          data-testid="composer-file-input"
          aria-label="画像やファイルを添付"
          onChange={(e) => {
            const list = Array.from(e.target.files ?? []);
            if (list.length > 0) onAttachFiles(list);
            e.target.value = "";
          }}
        />
      )}

      <div className="composer-foot">
        <div className="composer-left">
          {onAttachFiles && (
            <button
              type="button"
              className="composer-attach-btn"
              aria-label="画像・ファイルを添付"
              title="スクリーンショットやファイルを添付（⌘V 貼付・ドラッグ＆ドロップも対応）"
              disabled={disabled || busy || attaching}
              onClick={() => fileInputRef.current?.click()}
            >
              {attaching ? (
                <Loader2 size={14} className="spin" aria-hidden="true" />
              ) : (
                <Paperclip size={14} aria-hidden="true" />
              )}
              <span>添付</span>
            </button>
          )}
          {accessory}
          <span className="composer-hint">Enter で送信 / Shift+Enter で改行 / ⌘V でスクショ貼付</span>
        </div>
        <button type="submit" className="send-btn" aria-label="送信" disabled={!canSend}>
          {busy ? <Loader2 size={16} className="spin" aria-hidden="true" /> : <ArrowUp size={16} aria-hidden="true" />}
        </button>
      </div>
    </form>
  );
}
