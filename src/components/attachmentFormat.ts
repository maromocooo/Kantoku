import type { AttachmentRef } from "../api";

export const ATTACHMENTS_HEADER = "[添付ファイル]";

export interface PendingAttachment {
  ref: AttachmentRef;
  /** In-memory data URL for instant image thumbnail preview before & right after send. */
  previewUrl?: string | null;
}

export interface ParsedAttachment {
  mimeType: string;
  sizeLabel: string;
  name: string;
  path: string;
  isImage: boolean;
}

export function formatFileSize(bytes: number): string {
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)}KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
}

export function isImageMime(mime: string): boolean {
  return ["image/png", "image/jpeg", "image/jpg", "image/webp", "image/gif"].includes(mime.toLowerCase());
}

/** Canonical attachment block format shared with `src-tauri/src/attachments.rs`. */
export function appendAttachmentBlock(content: string, attachments: AttachmentRef[]): string {
  const trimmed = content.trim();
  if (attachments.length === 0) return trimmed;
  const lines = attachments.map(
    (a) => `- [${a.mime_type} | ${formatFileSize(a.size_bytes)}] ${a.name.replace(/[\r\n]+/g, " ")} (\`${a.path}\`)`,
  );
  const block = `${ATTACHMENTS_HEADER}\n${lines.join("\n")}`;
  return trimmed ? `${trimmed}\n\n${block}` : block;
}

const ATT_LINE_RE = /^- \[([^|\]]+)\|\s*([^\]]+)\]\s+(.+?)\s+\(`(.+)`\)$/;

/** Split a stored chat message into human text + parsed attachments. */
export function parseMessageAttachments(content: string): { text: string; attachments: ParsedAttachment[] } {
  const lines = content.replace(/\r\n?/g, "\n").split("\n");
  const textLines: string[] = [];
  const attachments: ParsedAttachment[] = [];
  let inBlock = false;

  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed === ATTACHMENTS_HEADER) {
      inBlock = true;
      continue;
    }
    if (inBlock) {
      const m = trimmed.match(ATT_LINE_RE);
      if (m) {
        const mimeType = m[1].trim();
        const sizeLabel = m[2].trim();
        const name = m[3].trim();
        const path = m[4].trim();
        attachments.push({
          mimeType,
          sizeLabel,
          name,
          path,
          isImage: isImageMime(mimeType),
        });
        continue;
      }
      if (!trimmed) {
        inBlock = false;
        continue;
      }
      inBlock = false;
    }
    textLines.push(line);
  }

  return {
    text: textLines.join("\n").trim(),
    attachments,
  };
}

/** Read a browser / WebView `File` object into a `data:<mime>;base64,...` string. */
export function fileToDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new Error("ファイルの読み込みに失敗しました"));
    };
    reader.onerror = () => reject(reader.error ?? new Error("ファイルの読み込みに失敗しました"));
    reader.readAsDataURL(file);
  });
}

/** Give anonymous clipboard screenshots a readable timestamped filename. */
export function normalizeAttachmentFileName(file: File, index = 0): string {
  const raw = (file.name ?? "").trim();
  const isGeneric = !raw || /^image\.(png|jpe?g|webp|gif)$/i.test(raw) || /^blob$/i.test(raw);
  if (!isGeneric) return raw;
  const now = new Date();
  const pad = (n: number) => String(n).padStart(2, "0");
  const stamp = `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`;
  const ext =
    file.type === "image/jpeg"
      ? "jpg"
      : file.type === "image/webp"
        ? "webp"
        : file.type === "image/gif"
          ? "gif"
          : file.type.startsWith("image/")
            ? "png"
            : "bin";
  const suffix = index > 0 ? `-${index + 1}` : "";
  return file.type.startsWith("image/") ? `screenshot-${stamp}${suffix}.${ext}` : `attachment-${stamp}${suffix}.${ext}`;
}
