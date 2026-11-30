/**
 * Helpers that turn raw orchestrator instructions and dense single-line worker
 * summaries into crisp, scannable copy for PartsBoardView, PlanCard, and
 * PartDetailModal.
 */

export interface SplitInstructions {
  /** Short, human-readable summary of what this part builds (for cards). */
  cardScope: string | null;
  /** Primary instruction markdown without embedded Q&A transcripts (for modal). */
  modalBody: string | null;
  /** Embedded pre-plan clarification Q&A transcript, if present (collapsible in modal). */
  clarifications: string | null;
}

export interface FormattedSummary {
  lead: string;
  bullets: string[];
}

const CLARIFY_HEADER_RE = /##\s*設計前の確認質問へのユーザー回答[^\n]*/;

function stripBoilerplate(text: string): string {
  return text
    .replace(/[^。\n]*KANTOKU_(?:VERIFY|USAGE|SUMMARY|QUESTION|OPTIONS)[^。\n]*[。\n]?/g, "")
    .replace(/過去の判断との一貫性を保つこと[:：][\s\S]*$/g, "")
    .replace(/Daihon\s*の最優先シナリオ[^。\n]*[。\n]?/g, "")
    .trim();
}

function clampSentence(text: string, maxChars: number): string {
  const flat = text.replace(/\s+/g, " ").trim();
  if (flat.length <= maxChars) return flat;
  const periodIdx = flat.indexOf("。");
  if (periodIdx > 15 && periodIdx < maxChars) {
    return flat.slice(0, periodIdx + 1);
  }
  return `${flat.slice(0, maxChars - 1).trimEnd()}…`;
}

/**
 * Parse `step.instructions` into a concise card scope, a clean modal body,
 * and an optional collapsible Q&A transcript (for older deterministic plans
 * that embedded the full request + clarification answers inside `要望「...」`).
 */
export function splitPartInstructions(instructions?: string | null): SplitInstructions {
  if (!instructions || !instructions.trim()) {
    return { cardScope: null, modalBody: null, clarifications: null };
  }

  let raw = instructions.trim();
  let clarifications: string | null = null;

  // Legacy deterministic wrapper: `要望「<raw request + optional ## Q&A>」を満たす<rest>`
  const wrapped = raw.match(/^要望「([\s\S]+?)」を満たす([\s\S]*)$/);
  if (wrapped) {
    const quoted = wrapped[1].trim();
    const rest = stripBoilerplate(wrapped[2]);
    const qMatch = quoted.match(CLARIFY_HEADER_RE);
    if (qMatch && qMatch.index !== undefined) {
      clarifications = quoted.slice(qMatch.index).trim();
    }
    const cleanRest = rest.replace(/^[\s、。]+/, "");
    const cardText = cleanRest ? `この要望を満たす${cleanRest}` : clampSentence(quoted.split(CLARIFY_HEADER_RE)[0], 110);
    return {
      cardScope: cardText ? clampSentence(cardText, 140) : null,
      modalBody: cardText || null,
      clarifications,
    };
  }

  // Standalone embedded `## 設計前の確認質問へのユーザー回答` section.
  const qMatch = raw.match(CLARIFY_HEADER_RE);
  if (qMatch && qMatch.index !== undefined) {
    clarifications = raw.slice(qMatch.index).trim();
    raw = raw.slice(0, qMatch.index).trim();
  }

  const cleanModal = stripBoilerplate(raw);
  const cardScope = cleanModal ? clampSentence(cleanModal, 140) : null;
  return {
    cardScope,
    modalBody: cleanModal || null,
    clarifications,
  };
}

/** Convenience wrapper returning the concise card description for a part. */
export function humanPartScope(instructions?: string | null): string | null {
  return splitPartInstructions(instructions).cardScope;
}

/** Split text on a delimiter character only when outside brackets/parens/backticks. */
function splitOutsideDelimiters(text: string, delimiter: string, keepDelimiter: boolean): string[] {
  const parts: string[] = [];
  let start = 0;
  let inCode = false;
  let depth = 0;

  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === "`") {
      inCode = !inCode;
      continue;
    }
    if (inCode) continue;
    if (ch === "(" || ch === "（" || ch === "「" || ch === "『" || ch === "[") {
      depth += 1;
    } else if ((ch === ")" || ch === "）" || ch === "」" || ch === "』" || ch === "]") && depth > 0) {
      depth -= 1;
    } else if (ch === delimiter && depth === 0) {
      const next = text[i + 1];
      if (keepDelimiter && (next === "」" || next === "』" || next === ")" || next === "）")) {
        continue;
      }
      const seg = text.slice(start, keepDelimiter ? i + 1 : i).trim();
      if (seg) parts.push(seg);
      start = i + 1;
    }
  }
  const tail = text.slice(start).trim();
  if (tail) parts.push(tail);
  return parts;
}

/**
 * Turn a dense single-line worker summary into a bold lead sentence plus
 * scannable bullet points. Short single-sentence summaries remain as a single
 * lead with no bullets.
 */
export function formatPartSummary(summary: string): FormattedSummary {
  const trimmed = summary.trim();
  if (!trimmed) return { lead: "", bullets: [] };

  // Already multi-line / bulleted text: first line is the lead, rest are bullets.
  const rawLines = trimmed
    .split(/\r?\n/)
    .map((l) => l.trim())
    .filter(Boolean);
  if (rawLines.length > 1) {
    const lead = rawLines[0].replace(/^[-*•・]\s+/, "");
    const bullets = rawLines.slice(1).map((l) => l.replace(/^[-*•・]\s+/, ""));
    return { lead, bullets };
  }

  const sentences = splitOutsideDelimiters(trimmed, "。", true);
  if (sentences.length <= 1 && trimmed.length <= 110) {
    return { lead: trimmed, bullets: [] };
  }

  const lead = sentences[0] ?? trimmed;
  const bullets: string[] = [];

  const expandSentence = (sentence: string) => {
    if (sentence.length > 90) {
      const clauses = splitOutsideDelimiters(sentence, "、", false);
      if (clauses.length >= 4) {
        for (const c of clauses) {
          if (c) bullets.push(c);
        }
        return;
      }
    }
    bullets.push(sentence);
  };

  if (sentences.length === 1) {
    // One super-long run-on sentence: split its top-level `、` clauses into bullets.
    const clauses = splitOutsideDelimiters(trimmed, "、", false);
    if (clauses.length >= 3) {
      return { lead: clauses[0], bullets: clauses.slice(1) };
    }
    return { lead: trimmed, bullets: [] };
  }

  for (const s of sentences.slice(1)) {
    expandSentence(s);
  }
  return { lead, bullets };
}
