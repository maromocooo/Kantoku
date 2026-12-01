import { Fragment, type ReactNode } from "react";
import CopyButton from "./CopyButton";

/**
 * Small, dependency-free Markdown renderer for overseer replies. Supports
 * headings, paragraphs, ordered / unordered lists, fenced code blocks (with a
 * copy button), blockquotes, horizontal rules, inline code, bold, italics
 * and links. Output is React elements only (no innerHTML), so it is safe.
 */
export default function Markdown({ text, className }: { text: string; className?: string }) {
  return <div className={className ? `markdown ${className}` : "markdown"}>{renderBlocks(text)}</div>;
}

type Block =
  | { t: "h"; level: number; text: string }
  | { t: "p"; text: string }
  | { t: "ul" | "ol"; items: string[]; start: number }
  | { t: "code"; lang: string; code: string }
  | { t: "quote"; text: string }
  | { t: "hr" };

export function parseBlocks(src: string): Block[] {
  const lines = src.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = line.match(/^\s*```\s*([\w+-]*)\s*$/);
    if (fence) {
      const code: string[] = [];
      i += 1;
      while (i < lines.length && !/^\s*```\s*$/.test(lines[i])) {
        code.push(lines[i]);
        i += 1;
      }
      i += 1; // closing fence
      blocks.push({ t: "code", lang: fence[1] ?? "", code: code.join("\n") });
      continue;
    }
    if (!line.trim()) {
      i += 1;
      continue;
    }
    const h = line.match(/^(#{1,6})\s+(.*)$/);
    if (h) {
      blocks.push({ t: "h", level: h[1].length, text: h[2].trim() });
      i += 1;
      continue;
    }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) {
      blocks.push({ t: "hr" });
      i += 1;
      continue;
    }
    if (/^\s*>/.test(line)) {
      const q: string[] = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) {
        q.push(lines[i].replace(/^\s*>\s?/, ""));
        i += 1;
      }
      blocks.push({ t: "quote", text: q.join("\n") });
      continue;
    }
    const ul = /^\s*[-*+]\s+/;
    const ol = /^\s*(\d+)[.)]\s+/;
    if (ul.test(line) || ol.test(line)) {
      const ordered = ol.test(line);
      const re = ordered ? ol : ul;
      const start = ordered ? Number(line.match(ol)?.[1] ?? 1) : 1;
      const items: string[] = [];
      while (i < lines.length && (re.test(lines[i]) || (/^\s{2,}\S/.test(lines[i]) && items.length))) {
        if (re.test(lines[i])) items.push(lines[i].replace(re, ""));
        else items[items.length - 1] += `\n${lines[i].trim()}`;
        i += 1;
      }
      blocks.push({ t: ordered ? "ol" : "ul", items, start });
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^(#{1,6})\s/.test(lines[i]) &&
      !/^\s*```/.test(lines[i]) &&
      !/^\s*>/.test(lines[i]) &&
      !ul.test(lines[i]) &&
      !ol.test(lines[i])
    ) {
      para.push(lines[i]);
      i += 1;
    }
    blocks.push({ t: "p", text: para.join("\n") });
  }
  return blocks;
}

function renderBlocks(src: string): ReactNode[] {
  return parseBlocks(src).map((b, idx) => {
    switch (b.t) {
      case "h": {
        const level = Math.min(6, b.level + 1) as 2 | 3 | 4 | 5 | 6;
        const Tag = `h${level}` as const;
        return (
          <Tag key={idx} className="md-heading">
            {inline(b.text)}
          </Tag>
        );
      }
      case "p":
        return <p key={idx}>{inlineWithBreaks(b.text)}</p>;
      case "ul":
        return (
          <ul key={idx}>
            {b.items.map((it, j) => (
              <li key={j}>{inlineWithBreaks(it)}</li>
            ))}
          </ul>
        );
      case "ol":
        return (
          <ol key={idx} start={b.start}>
            {b.items.map((it, j) => (
              <li key={j}>{inlineWithBreaks(it)}</li>
            ))}
          </ol>
        );
      case "code":
        return (
          <div key={idx} className="md-code">
            <div className="md-code-head">
              <span>{b.lang || "code"}</span>
              <CopyButton text={b.code} label="コードをコピー" />
            </div>
            <pre>
              <code>{b.code}</code>
            </pre>
          </div>
        );
      case "quote":
        return <blockquote key={idx}>{inlineWithBreaks(b.text)}</blockquote>;
      case "hr":
        return <hr key={idx} />;
      default:
        return null;
    }
  });
}

function inlineWithBreaks(text: string): ReactNode[] {
  return text.split("\n").map((line, i, arr) => (
    <Fragment key={i}>
      {inline(line)}
      {i < arr.length - 1 && <br />}
    </Fragment>
  ));
}

const INLINE =
  /(`[^`]+`)|(\*\*[^*]+\*\*)|(\[[^\]]+\]\([^)\s]+\))|(\*[^*\s][^*]*\*)|((?:^|[^A-Za-z0-9_])_[^_\s](?:[^_]*[^_\s])?_(?![A-Za-z0-9_]))/g;

export function inline(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let key = 0;
  for (const m of text.matchAll(INLINE)) {
    const idx = m.index ?? 0;
    if (idx > last) out.push(text.slice(last, idx));
    const tok = m[0];
    if (tok.startsWith("`")) out.push(<code key={key++}>{tok.slice(1, -1)}</code>);
    else if (tok.startsWith("**")) out.push(<strong key={key++}>{inline(tok.slice(2, -2))}</strong>);
    else if (tok.startsWith("[")) {
      const lm = tok.match(/^\[([^\]]+)\]\(([^)\s]+)\)$/);
      const href = lm?.[2] ?? "";
      const safe = /^(https?:|mailto:)/.test(href);
      out.push(
        safe ? (
          <a key={key++} href={href} target="_blank" rel="noreferrer">
            {lm?.[1]}
          </a>
        ) : (
          <span key={key++} className="md-link">
            {lm?.[1]}
          </span>
        ),
      );
    } else if (m[5]) {
      if (tok.startsWith("_")) {
        out.push(<em key={key++}>{tok.slice(1, -1)}</em>);
      } else {
        out.push(tok[0]);
        out.push(<em key={key++}>{tok.slice(2, -1)}</em>);
      }
    } else out.push(<em key={key++}>{tok.slice(1, -1)}</em>);
    last = idx + tok.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
