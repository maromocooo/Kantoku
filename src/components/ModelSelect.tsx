import { useRef, useState } from "react";
import type { ModelCatalog, ModelOption } from "../api";

export const CUSTOM_MODEL_VALUE = "__custom__";

/**
 * Curated numbered model lists mirrored from `src-tauri/src/models.rs`.
 * Used immediately on first paint and merged with live results from
 * `list_available_models` (`agy models` / Codex local cache).
 */
export const BUILTIN_MODEL_CATALOG: ModelCatalog = {
  claude: [
    { id: "claude-opus-5-5", label: "Claude Opus 5.5（claude-opus-5-5）", source: "builtin" },
    { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5（claude-sonnet-5-5）", source: "builtin" },
    { id: "claude-haiku-5-5", label: "Claude Haiku 5.5（claude-haiku-5-5）", source: "builtin" },
    { id: "claude-fable-5-2", label: "Claude Fable 5.2（claude-fable-5-2）", source: "builtin" },
    { id: "claude-opus-4-6", label: "Claude Opus 4.6（claude-opus-4-6・旧世代）", source: "builtin" },
    { id: "claude-sonnet-4-6", label: "Claude Sonnet 4.6（claude-sonnet-4-6・旧世代）", source: "builtin" },
    { id: "opus", label: "Claude Opus 5.5（最新エイリアス: opus）", source: "builtin" },
    { id: "sonnet", label: "Claude Sonnet 5.5（最新エイリアス: sonnet）", source: "builtin" },
    { id: "fable", label: "Claude Fable 5.2（最新エイリアス: fable）", source: "builtin" },
    { id: "haiku", label: "Claude Haiku 5.5（最新エイリアス: haiku）", source: "builtin" },
  ],
  codex: [
    { id: "gpt-6.1-sol", label: "GPT-6.1 Sol（gpt-6.1-sol）", source: "builtin" },
    { id: "gpt-6.1-terra", label: "GPT-6.1 Terra（gpt-6.1-terra）", source: "builtin" },
    { id: "gpt-6-astra", label: "GPT-6 Astra（gpt-6-astra）", source: "builtin" },
    { id: "gpt-6-luna", label: "GPT-6 Luna（gpt-6-luna）", source: "builtin" },
    { id: "gpt-5.6-sol", label: "GPT-5.6 Sol（gpt-5.6-sol）", source: "builtin" },
    { id: "gpt-5.6-terra", label: "GPT-5.6 Terra（gpt-5.6-terra）", source: "builtin" },
    { id: "gpt-5.4", label: "GPT-5.4（gpt-5.4）", source: "builtin" },
    { id: "gpt-5.3-codex", label: "GPT-5.3 Codex（gpt-5.3-codex）", source: "builtin" },
  ],
  agy: [
    { id: "gemini-4-neon", label: "Gemini 4 Neon（gemini-4-neon）", source: "builtin", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "gemini-4-carbon", label: "Gemini 4 Carbon（gemini-4-carbon）", source: "builtin", efforts: ["low", "medium", "high"] },
    { id: "gemini-4-argon", label: "Gemini 4 Argon（gemini-4-argon）", source: "builtin", efforts: ["low", "medium", "high"] },
    { id: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen（gemini-4-hydrogen）", source: "builtin", efforts: ["low", "medium", "high", "xhigh"] },
    { id: "gemini-3.8-flash", label: "Gemini 3.8 Flash（gemini-3.8-flash）", source: "builtin", efforts: ["low", "medium", "high"] },
    { id: "claude-opus-5-5", label: "Claude Opus 5.5（claude-opus-5-5）", source: "builtin", efforts: ["low", "medium", "high"] },
    { id: "claude-sonnet-5-5", label: "Claude Sonnet 5.5（claude-sonnet-5-5）", source: "builtin", efforts: ["low", "medium", "high"] },
    { id: "gemini-pro-orchestrator-neon", label: "Orchestrator (Neon)（gemini-pro-orchestrator-neon）", source: "builtin", efforts: [] },
    { id: "gpt-oss-120b-medium", label: "GPT-OSS 120B (Medium)（gpt-oss-120b-medium）", source: "builtin", efforts: [] },
  ],
};

const CLAUDE_CLI_ALIASES = new Set(["opus", "sonnet", "fable", "haiku"]);

/** Explicit versioned Anthropic API model IDs (excludes bare CLI aliases). */
export function claudeApiModels(options: ModelOption[]): ModelOption[] {
  return options.filter((o) => !CLAUDE_CLI_ALIASES.has(o.id));
}

interface Props {
  ariaLabel: string;
  value: string;
  options: ModelOption[];
  allowDefault?: boolean;
  defaultLabel?: string;
  customPlaceholder?: string;
  onChange: (value: string) => void;
}

/**
 * Dropdown model picker with explicit version numbering and a "カスタム入力…"
 * escape hatch for brand-new or self-hosted model IDs.
 */
export default function ModelSelect({
  ariaLabel,
  value,
  options,
  allowDefault = false,
  defaultLabel = "CLI 既定",
  customPlaceholder = "モデル ID を入力",
  onChange,
}: Props) {
  const isPreset = (v: string) => (v === "" && allowDefault) || options.some((o) => o.id === v);
  const [manualCustom, setManualCustom] = useState(false);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const showCustom = manualCustom || !isPreset(value);
  const selectValue = showCustom ? CUSTOM_MODEL_VALUE : value;

  function handleSelect(next: string) {
    if (next === CUSTOM_MODEL_VALUE) {
      setManualCustom(true);
      queueMicrotask(() => inputRef.current?.focus());
      return;
    }
    setManualCustom(false);
    onChange(next);
  }

  return (
    <div className="model-select">
      <select aria-label={ariaLabel} value={selectValue} onChange={(e) => handleSelect(e.target.value)}>
        {allowDefault && <option value="">{defaultLabel}</option>}
        {options.map((o) => (
          <option key={o.id} value={o.id}>
            {o.label}
          </option>
        ))}
        <option value={CUSTOM_MODEL_VALUE}>カスタム入力…</option>
      </select>
      {showCustom && (
        <input
          ref={inputRef}
          className="model-custom-input"
          aria-label={`${ariaLabel}（カスタム入力）`}
          placeholder={customPlaceholder}
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
      )}
    </div>
  );
}
