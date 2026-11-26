import { useState } from "react";
import { Check, Copy } from "lucide-react";

/** One-click copy to the clipboard with a short confirmation state. */
export default function CopyButton({ text, label = "コピー" }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  async function copy() {
    try {
      await navigator.clipboard?.writeText(text);
    } catch {
      /* clipboard may be unavailable (permissions); still show feedback */
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1400);
  }
  return (
    <button
      type="button"
      className={copied ? "copy-btn copied" : "copy-btn"}
      onClick={copy}
      aria-label={label}
      title={label}
    >
      {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
      <span>{copied ? "コピーしました" : "コピー"}</span>
    </button>
  );
}
