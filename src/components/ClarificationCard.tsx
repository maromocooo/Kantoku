import { useEffect, useState } from "react";
import { Check, HelpCircle, Loader2, Send, SkipForward, Smartphone, Sparkles } from "lucide-react";
import type { ClarificationAnswerInput, PendingQuestion } from "../api";
import { inline } from "./Markdown";

interface Props {
  question: PendingQuestion;
  submitting?: boolean;
  notifyEnabled?: boolean;
  onSubmit: (answers: ClarificationAnswerInput[], skip: boolean) => void;
}

/** Preserve half-filled clarification answers across tab switches (cleared on submit). */
const clarifyDrafts = new Map<
  string,
  { selected: Record<string, string>; custom: Record<string, string> }
>();

/**
 * Interactive card for pre-plan design clarifications (unbounded question count)
 * and non-blocking execution blocker questions. Users can pick options, write
 * custom answers, apply all recommended defaults in one click, or skip.
 */
export default function ClarificationCard({
  question,
  submitting = false,
  notifyEnabled = false,
  onSubmit,
}: Props) {
  const [selected, setSelected] = useState<Record<string, string>>({});
  const [custom, setCustom] = useState<Record<string, string>>({});

  // Restore saved draft when returning from another tab, or pre-select recommended options.
  useEffect(() => {
    const saved = clarifyDrafts.get(question.id);
    if (saved) {
      setSelected(saved.selected);
      setCustom(saved.custom);
      return;
    }
    const initial: Record<string, string> = {};
    for (const q of question.questions) {
      const rec = q.options.find((o) => o.recommended) ?? q.options[0];
      if (rec) initial[q.id] = rec.label;
    }
    setSelected(initial);
    setCustom({});
  }, [question.id, question.questions]);

  function updateDraft(nextSelected: Record<string, string>, nextCustom: Record<string, string>) {
    setSelected(nextSelected);
    setCustom(nextCustom);
    clarifyDrafts.set(question.id, { selected: nextSelected, custom: nextCustom });
  }

  function handleSubmit(answers: ClarificationAnswerInput[], skip: boolean) {
    clarifyDrafts.delete(question.id);
    onSubmit(answers, skip);
  }

  function collectAnswers(): ClarificationAnswerInput[] {
    return question.questions
      .map((q) => {
        const free = (custom[q.id] ?? "").trim();
        const picked = selected[q.id] ?? "";
        return {
          question_id: q.id,
          answer: free || picked,
        };
      })
      .filter((a) => a.answer.length > 0);
  }

  function applyRecommendedAll() {
    const rec: Record<string, string> = {};
    for (const q of question.questions) {
      const pick = q.options.find((o) => o.recommended) ?? q.options[0];
      if (pick) rec[q.id] = pick.label;
    }
    updateDraft(rec, {});
  }

  const isPrePlan = question.kind === "pre_plan";
  const answers = collectAnswers();

  return (
    <section
      className={`clarify-card kind-${question.kind}`}
      aria-label={isPrePlan ? "設計前の確認質問" : "作業中の確認質問"}
      data-testid="clarification-card"
      data-question-id={question.id}
    >
      <header className="clarify-head">
        <div className="clarify-title-row">
          <HelpCircle size={16} aria-hidden="true" />
          <div>
            <p className="eyebrow">{isPrePlan ? "設計前の作戦会議" : "作業中のブロッカー確認"}</p>
            <h4>
              {isPrePlan
                ? `プランを作る前に ${question.questions.length} 点確認させてください`
                : `パーツ作業を進めるための確認事項（他パーツは並列で進行中）`}
            </h4>
          </div>
        </div>
        {notifyEnabled && (
          <span className="clarify-ntfy-pill" title="スマホの ntfy 通知からも回答できます">
            <Smartphone size={12} aria-hidden="true" />
            ntfy 返信対応
          </span>
        )}
      </header>

      {question.intro && <p className="clarify-intro">{inline(question.intro)}</p>}

      <ol className="clarify-list">
        {question.questions.map((item, idx) => {
          const curSel = selected[item.id] ?? "";
          const curFree = custom[item.id] ?? "";
          return (
            <li key={item.id} className="clarify-item" data-testid="clarify-question-item">
              <div className="clarify-q-head">
                <span className="clarify-q-num">Q{idx + 1}</span>
                <strong>{inline(item.question)}</strong>
              </div>
              {item.why && <p className="clarify-why">{inline(item.why)}</p>}

              {item.options.length > 0 && (
                <div className="clarify-options" role="group" aria-label={`Q${idx + 1} の選択肢`}>
                  {item.options.map((opt) => {
                    const active = !curFree.trim() && curSel === opt.label;
                    return (
                      <button
                        key={opt.label}
                        type="button"
                        className={`clarify-opt${active ? " active" : ""}${opt.recommended ? " recommended" : ""}`}
                        aria-pressed={active}
                        disabled={submitting}
                        onClick={() => {
                          updateDraft({ ...selected, [item.id]: opt.label }, { ...custom, [item.id]: "" });
                        }}
                      >
                        <div className="clarify-opt-top">
                          <span className="clarify-opt-check" aria-hidden="true">
                            {active ? <Check size={11} strokeWidth={3} /> : null}
                          </span>
                          <span className="clarify-opt-label">{opt.label}</span>
                          {opt.recommended && <span className="clarify-rec-tag">おすすめ</span>}
                        </div>
                        {opt.detail && <span className="clarify-opt-detail">{opt.detail}</span>}
                      </button>
                    );
                  })}
                </div>
              )}

              <input
                type="text"
                className="clarify-custom-input"
                value={curFree}
                disabled={submitting}
                onChange={(e) => updateDraft(selected, { ...custom, [item.id]: e.target.value })}
                placeholder={
                  item.options.length > 0
                    ? "その他・細かい条件があれば自由に入力（入力するとこちらを優先）"
                    : "回答を入力してください"
                }
                aria-label={`Q${idx + 1} の自由記述回答`}
              />
            </li>
          );
        })}
      </ol>

      <footer className="clarify-foot">
        <div className="clarify-foot-left">
          {question.questions.some((q) => q.options.length > 0) && (
            <button
              type="button"
              className="btn ghost sm"
              disabled={submitting}
              onClick={applyRecommendedAll}
            >
              <Sparkles size={12} aria-hidden="true" />
              おすすめを全部選ぶ
            </button>
          )}
          {isPrePlan && (
            <button
              type="button"
              className="btn ghost sm"
              disabled={submitting}
              onClick={() => handleSubmit([], true)}
            >
              <SkipForward size={12} aria-hidden="true" />
              スキップしてお任せでプラン作成
            </button>
          )}
        </div>
        <button
          type="button"
          className="btn primary"
          disabled={submitting || answers.length === 0}
          onClick={() => handleSubmit(answers, false)}
        >
          {submitting ? <Loader2 size={14} className="spin" aria-hidden="true" /> : <Send size={14} aria-hidden="true" />}
          {isPrePlan ? "この回答でプランを作成" : "この回答で作業を再開"}
        </button>
      </footer>
    </section>
  );
}
