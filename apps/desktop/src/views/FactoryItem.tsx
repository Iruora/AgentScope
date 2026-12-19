import {
  ArrowLeft,
  Ban,
  Brain,
  Check,
  CircleCheck,
  CircleStop,
  CircleX,
  ExternalLink,
  FileDiff,
  GitPullRequest,
  GitBranch,
  MessageSquare,
  MonitorCheck,
  Play,
  RotateCcw,
  Shield,
  Terminal,
  TriangleAlert,
  Undo2,
  Wrench,
} from "lucide-react";
import { useState } from "react";

import {
  Button,
  Card,
  Code,
  Dot,
  Label,
  LiveChip,
  Notice,
  Pill,
  SectionTitle,
  cx,
  toneText,
  type Tone,
} from "../components/ui";
import {
  isRunning,
  openExternal,
  reviewLink,
  itemRef,
  kindTones,
  sourceNames,
  stages,
  stateLabels,
  useCloseItem,
  useDecide,
  useFactoryDiff,
  useFactoryItem,
  useFactoryLessons,
  useOpenReview,
  useFactoryRepos,
  useRequeue,
  useRunItem,
  useStopItem,
  type StageStatus,
} from "../lib/factory";
import { basename, clockTime, elapsed, usd } from "../lib/format";
import type {
  DecisionKind,
  ItemDetail,
  ItemEvent,
  LoopEvent,
  RepoConfig,
  StoredEvent,
  TryReport,
} from "../lib/types";
import { useNow } from "../lib/useNow";

const stateTones: Record<string, Tone> = {
  queued: "neutral",
  claimed: "accent",
  context: "accent",
  acting: "accent",
  verifying: "accent",
  in_review: "warn",
  merging: "work",
  shipped: "work",
  needs_you: "danger",
  closed: "neutral",
};

/** One work item: its loop live, its tries and checks, and the review gate. */
export function FactoryItem({
  id,
  onBack,
}: {
  id: string;
  onBack: () => void;
}) {
  const detail = useFactoryItem(id);
  const repos = useFactoryRepos();
  const now = useNow(1000);

  if (detail.isError) {
    return (
      <div className="flex flex-col gap-4">
        <BackLink onBack={onBack} />
        <Notice tone="danger" icon={TriangleAlert}>
          {detail.error.message}
        </Notice>
      </div>
    );
  }
  if (!detail.data) return null;

  const { item, live } = detail.data;
  const config = repos.data?.find((r) => r.path === item.repo)?.config ?? null;
  const running = isRunning(item.state);
  const tries = live?.tries ?? [];
  const lastTry = tries.at(-1)?.report;

  return (
    <div className="flex flex-col gap-5">
      <BackLink onBack={onBack} />

      <header className="flex flex-wrap items-start justify-between gap-4">
        <div className="min-w-0">
          <div className="mb-2 flex items-center gap-1.5">
            <Pill tone={kindTones[item.kind]}>{item.kind}</Pill>
            <Pill tone={stateTones[item.state]}>{stateLabels[item.state]}</Pill>
            {running && <LiveChip />}
            <span className="font-mono text-[11px] text-subtle">
              {itemRef(item)}
            </span>
          </div>
          <h1 className="text-[22px] leading-tight font-bold tracking-[-0.4px] text-ink">
            {item.title}
          </h1>
          <p className="mt-1.5 flex flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-muted">
            <span>{basename(item.repo)}</span>
            {item.tries > 0 && (
              <span>
                Try {item.tries}
                {config ? ` of ${config.max_tries}` : ""}
              </span>
            )}
            {live?.spent_usd != null && (
              <span>{usd(live.spent_usd)} spent</span>
            )}
            {running && live && (
              <span>Running {elapsed(live.started_at, now)}</span>
            )}
            {item.link && (
              <a
                href={item.link}
                onClick={(e) => {
                  e.preventDefault();
                  void openExternal(item.link!);
                }}
                className="inline-flex items-center gap-1 text-accent-text hover:underline"
              >
                {item.source === "app" ? "Link" : `Open in ${sourceNames[item.source]}`} <ExternalLink size={11} aria-hidden />
              </a>
            )}
          </p>
        </div>
        <Actions detail={detail.data} />
      </header>

      <Stages state={item.state} tries={item.tries} lastTry={lastTry} />

      <div className="grid grid-cols-[minmax(0,1fr)_300px] gap-5">
        <div className="flex min-w-0 flex-col gap-5">
          {item.state === "in_review" && <ReviewGate item={item} />}
          {item.state === "needs_you" && <NeedsYou detail={detail.data} />}

          {(item.body || item.acceptance.length > 0) && (
            <Card className="flex flex-col gap-3 p-4">
              {item.body && (
                <p className="text-[12.5px] leading-relaxed whitespace-pre-wrap text-ink-2">
                  {item.body}
                </p>
              )}
              {item.acceptance.length > 0 && (
                <div>
                  <Label className="mb-1.5">Done when</Label>
                  <ul className="flex flex-col gap-1">
                    {item.acceptance.map((a) => (
                      <li key={a} className="flex gap-2 text-[12px] text-ink-2">
                        <Check
                          size={13}
                          className="mt-0.5 shrink-0 text-subtle"
                          aria-hidden
                        />
                        {a}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </Card>
          )}

          {live && live.activity.length > 0 && (
            <Activity events={live.activity} running={live.running} />
          )}

          {tries.length > 0 && (
            <section className="flex flex-col gap-2.5">
              <SectionTitle count={tries.length}>Tries</SectionTitle>
              {[...tries].reverse().map((t) => (
                <TryCard key={t.number} number={t.number} report={t.report} />
              ))}
            </section>
          )}

          {(item.state === "in_review" ||
            item.state === "merging" ||
            item.state === "shipped") && <Diff id={item.id} />}

          <Timeline history={detail.data.history} />
        </div>

        <aside className="flex flex-col gap-4">
          <Walls config={config} worktree={detail.data.worktree} />
          <Lessons repo={item.repo} />
        </aside>
      </div>
    </div>
  );
}

function BackLink({ onBack }: { onBack: () => void }) {
  return (
    <button
      type="button"
      onClick={onBack}
      className="flex w-fit items-center gap-1.5 text-[12px] font-semibold text-muted hover:text-ink"
    >
      <ArrowLeft size={14} aria-hidden />
      Factory
    </button>
  );
}

function Actions({ detail }: { detail: ItemDetail }) {
  const { item } = detail;
  const stop = useStopItem();
  const run = useRunItem();
  const close = useCloseItem();
  const error = stop.error ?? run.error ?? close.error;
  return (
    <div className="flex flex-col items-end gap-1.5">
      <div className="flex gap-2">
        {isRunning(item.state) && (
          <Button
            icon={CircleStop}
            disabled={stop.isPending}
            onClick={() => stop.mutate(item.id)}
          >
            Stop loop
          </Button>
        )}
        {item.state === "queued" && (
          <Button
            variant="primary"
            icon={Play}
            disabled={run.isPending}
            onClick={() => run.mutate({ id: item.id })}
          >
            Run now
          </Button>
        )}
        {(item.state === "queued" || item.state === "needs_you") && (
          <Button
            icon={Ban}
            disabled={close.isPending}
            onClick={() => close.mutate(item.id)}
          >
            Close
          </Button>
        )}
      </div>
      {error && <p className="text-[11px] text-danger-text">{error.message}</p>}
    </div>
  );
}

const stageInfo = [
  {
    key: "context",
    label: "Context",
    icon: Brain,
    detail: "Worktree, branch, lessons and the item",
  },
  {
    key: "act",
    label: "Act",
    icon: Wrench,
    detail: "The agent makes the change",
  },
  {
    key: "verify",
    label: "Verify",
    icon: Shield,
    detail: "Walls, your commands, done-when",
  },
] as const;

function Stages({
  state,
  tries,
  lastTry,
}: {
  state: ItemDetail["item"]["state"];
  tries: number;
  lastTry?: TryReport;
}) {
  const s = stages(state);
  return (
    <div className="grid grid-cols-3 gap-3">
      {stageInfo.map(({ key, label, icon: Icon, detail }) => {
        const status: StageStatus = s[key];
        let note: string = detail;
        if (key === "act" && tries > 0) note = `Try ${tries}`;
        if (key === "verify" && lastTry && status !== "running") {
          const passed = lastTry.checks.filter((c) => c.passed).length;
          note = `${passed} of ${lastTry.checks.length} checks passed`;
        }
        return (
          <Card
            key={key}
            className={cx(
              "flex items-center gap-3 px-4 py-3",
              status === "running" && "border-accent/60 ring-2 ring-accent/15",
            )}
          >
            <span
              className={cx(
                "grid size-8 shrink-0 place-items-center rounded-[9px]",
                status === "done"
                  ? "bg-work-soft text-work-text"
                  : status === "running"
                    ? "bg-accent-soft text-accent-text"
                    : "bg-surface-3 text-subtle",
              )}
            >
              {status === "done" ? (
                <Check size={16} aria-hidden />
              ) : (
                <Icon
                  size={16}
                  aria-hidden
                  className={status === "running" ? "animate-live" : ""}
                />
              )}
            </span>
            <div className="min-w-0">
              <p className="text-[12.5px] font-bold text-ink">{label}</p>
              <p className="truncate text-[11px] text-muted">{note}</p>
            </div>
          </Card>
        );
      })}
    </div>
  );
}

function Activity({
  events,
  running,
}: {
  events: LoopEvent[];
  running: boolean;
}) {
  const shown = events
    .filter((e) => e.kind !== "usage")
    .slice(-30)
    .reverse();
  return (
    <section className="flex flex-col gap-2.5">
      <div className="flex items-center gap-2">
        <SectionTitle>Live activity</SectionTitle>
        {running && <LiveChip />}
      </div>
      <Card className="flex max-h-[320px] flex-col divide-y divide-line-soft overflow-y-auto">
        {shown.map((e, i) => (
          <ActivityRow key={`${events.length - i}`} event={e} />
        ))}
      </Card>
    </section>
  );
}

function ActivityRow({ event }: { event: LoopEvent }) {
  let icon = Terminal;
  let text = "";
  let tone: Tone = "neutral";
  switch (event.kind) {
    case "started":
      icon = Play;
      text = "Agent started";
      tone = "accent";
      break;
    case "tool":
      icon =
        event.name.toLowerCase() === "bash" || event.name === "shell"
          ? Terminal
          : Wrench;
      text = event.detail ? `${event.name}: ${event.detail}` : event.name;
      break;
    case "message":
      icon = MessageSquare;
      text = event.text;
      tone = "ask";
      break;
    case "finished":
      icon = event.ok ? CircleCheck : CircleX;
      text = event.ok
        ? "Agent finished its turn"
        : `Agent stopped: ${event.error ?? "error"}`;
      tone = event.ok ? "work" : "danger";
      break;
    default:
      return null;
  }
  const Icon = icon;
  return (
    <div className="flex items-start gap-2.5 px-3.5 py-2">
      <Icon
        size={13}
        className={cx(
          "mt-0.5 shrink-0",
          tone === "neutral" ? "text-subtle" : toneText[tone],
        )}
        aria-hidden
      />
      <p
        className={cx(
          "min-w-0 text-[11.5px] break-words text-ink-2",
          event.kind === "tool" && "font-mono text-[11px]",
        )}
      >
        {text.length > 400 ? `${text.slice(0, 400)}…` : text}
      </p>
    </div>
  );
}

function TryCard({ number, report }: { number: number; report: TryReport }) {
  const [open, setOpen] = useState<string | null>(null);
  return (
    <Card className="flex flex-col gap-2.5 p-4">
      <div className="flex items-center gap-2">
        <p className="text-[12.5px] font-bold text-ink">Try {number}</p>
        <Pill
          tone={
            report.passed ? "work" : report.cancelled ? "neutral" : "danger"
          }
        >
          {report.passed ? "Passed" : report.cancelled ? "Stopped" : "Failed"}
        </Pill>
        <span className="ml-auto text-[11px] text-subtle">
          {report.changed_files.length}{" "}
          {report.changed_files.length === 1 ? "file" : "files"} changed
          {report.cost_usd != null && ` · ${usd(report.cost_usd)}`}
        </span>
      </div>
      {report.reason && !report.passed && (
        <p className="text-[12px] text-danger-text">{report.reason}</p>
      )}
      {[...report.path_violations, ...report.command_violations].map((v) => (
        <Notice key={v} tone="danger" icon={Shield}>
          Wall hit: {v}
        </Notice>
      ))}
      {report.checks.length > 0 && (
        <ul className="flex flex-col gap-1">
          {report.checks.map((c) => (
            <li key={c.name}>
              <button
                type="button"
                onClick={() => setOpen(open === c.name ? null : c.name)}
                className="flex w-full items-center gap-2 rounded-[7px] px-1.5 py-1 text-left hover:bg-surface-2"
              >
                {c.passed ? (
                  <CircleCheck
                    size={14}
                    className="text-work-text"
                    aria-hidden
                  />
                ) : (
                  <CircleX size={14} className="text-danger-text" aria-hidden />
                )}
                <span className="min-w-0 flex-1">
                  <Code className="!text-ink-2">{c.name}</Code>
                </span>
                <span className="text-[10.5px] text-subtle">
                  {c.timed_out
                    ? "timed out"
                    : c.seconds != null
                      ? `${c.seconds.toFixed(1)}s`
                      : ""}
                </span>
              </button>
              {open === c.name && c.output_tail && (
                <pre className="mt-1 max-h-48 overflow-auto rounded-[8px] bg-surface-3 p-2.5 font-mono text-[10.5px] whitespace-pre-wrap text-muted">
                  {c.output_tail}
                </pre>
              )}
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

function ReviewGate({ item }: { item: ItemDetail["item"] }) {
  const id = item.id;
  const decide = useDecide();
  const reopen = useOpenReview();
  const review = reviewLink(item.review_url);
  const [openError, setOpenError] = useState<string | null>(null);
  const open = (url: string) => {
    setOpenError(null);
    openExternal(url).catch((e: Error) =>
      setOpenError(
        url.startsWith("mergeflow:")
          ? "Merge Flow did not open. Is it installed, and new enough to open links?"
          : e.message,
      ),
    );
  };
  const word = review?.kind === "mr" ? "merge request" : "pull request";
  const [note, setNote] = useState("");
  const send = (decision: DecisionKind) =>
    decide.mutate({
      item: id,
      decision,
      note: note.trim() || null,
      by: null,
      requeue: false,
    });
  return (
    <Card className="flex flex-col gap-3 border-warn/50 p-4">
      <div className="flex items-center gap-2">
        <Dot tone="warn" />
        <p className="text-[13px] font-bold text-ink">Ready for your review</p>
        {item.review_url && review && (
          <div className="ml-auto flex items-center gap-3">
            {review.mergeflow && (
              <Button size="sm" icon={MonitorCheck} onClick={() => open(review.mergeflow!)}>
                Open in Merge Flow
              </Button>
            )}
            <a
              href={item.review_url}
              onClick={(e) => {
                e.preventDefault();
                open(item.review_url!);
              }}
              className="inline-flex items-center gap-1 text-[12px] font-semibold text-accent-text hover:underline"
            >
              <GitPullRequest size={13} aria-hidden />
              {review.label}
              <ExternalLink size={11} aria-hidden />
            </a>
          </div>
        )}
      </div>
      {openError && <p className="text-[11.5px] text-danger-text">{openError}</p>}
      {item.review_note && (
        <Notice tone="warn" icon={TriangleAlert}>
          <div className="flex items-start gap-3">
            <span className="flex-1">{item.review_note}</span>
            <Button size="sm" icon={GitPullRequest} disabled={reopen.isPending} onClick={() => reopen.mutate(id)}>
              {reopen.isPending ? "Opening…" : "Try again"}
            </Button>
          </div>
          {reopen.isError && <p className="mt-1">{reopen.error.message}</p>}
        </Notice>
      )}
      <p className="text-[12px] text-muted">
        Every check passed. Read the changes below
        {review?.mergeflow ? " or in Merge Flow" : ""}, then approve
        (squash-merges the {word}), ask for changes (the note goes into the next
        try and onto the {word}), or reject (closes the {word}).
      </p>
      <textarea
        rows={3}
        value={note}
        onChange={(e) => setNote(e.target.value)}
        placeholder="Note for the agent (needed for Request changes)"
        className="w-full rounded-[9px] border border-line bg-surface px-3 py-2 text-[12.5px] text-ink placeholder:text-subtle"
      />
      {decide.isError && (
        <p className="text-[11.5px] text-danger-text">{decide.error.message}</p>
      )}
      <div className="flex justify-end gap-2">
        <Button
          icon={CircleX}
          disabled={decide.isPending}
          onClick={() => send("reject")}
        >
          Reject
        </Button>
        <Button
          icon={Undo2}
          disabled={decide.isPending || !note.trim()}
          onClick={() => send("changes")}
        >
          Request changes
        </Button>
        <Button
          variant="primary"
          icon={Check}
          disabled={decide.isPending}
          onClick={() => send("approve")}
        >
          {decide.isPending && decide.variables?.decision === "approve"
            ? "Merging…"
            : item.review_url
              ? "Approve and merge"
              : "Approve"}
        </Button>
      </div>
    </Card>
  );
}

function NeedsYou({ detail }: { detail: ItemDetail }) {
  const requeue = useRequeue();
  const reason = lastReason(detail.history);
  return (
    <Card className="flex flex-col gap-3 border-danger/40 p-4">
      <div className="flex items-center gap-2">
        <TriangleAlert size={15} className="text-danger-text" aria-hidden />
        <p className="text-[13px] font-bold text-ink">
          The loop stopped and needs you
        </p>
      </div>
      {reason && <p className="text-[12px] text-ink-2">{reason}</p>}
      <p className="text-[12px] text-muted">
        Fix what blocked it (a setting, a flaky check, a clearer description),
        then send it back to the queue.
      </p>
      {requeue.isError && (
        <p className="text-[11.5px] text-danger-text">
          {requeue.error.message}
        </p>
      )}
      <div className="flex justify-end">
        <Button
          variant="primary"
          icon={RotateCcw}
          disabled={requeue.isPending}
          onClick={() => requeue.mutate(detail.item.id)}
        >
          Back to the queue
        </Button>
      </div>
    </Card>
  );
}

function lastReason(history: StoredEvent[]): string | null {
  for (const e of [...history].reverse()) {
    const ev = e.event;
    if ("reason" in ev && typeof ev.reason === "string" && ev.reason)
      return ev.reason;
  }
  return null;
}

function Diff({ id }: { id: string }) {
  const [open, setOpen] = useState(true);
  const diff = useFactoryDiff(id, open);
  return (
    <section className="flex flex-col gap-2.5">
      <button
        type="button"
        onClick={() => setOpen(!open)}
        className="flex items-center gap-2 text-left"
      >
        <FileDiff size={15} className="text-muted" aria-hidden />
        <SectionTitle>Files changed</SectionTitle>
      </button>
      {open && (
        <Card className="overflow-hidden">
          {diff.isError && (
            <p className="p-4 text-[12px] text-danger-text">
              {diff.error.message}
            </p>
          )}
          {diff.data === "" && (
            <p className="p-4 text-[12px] text-muted">
              No changes on the branch.
            </p>
          )}
          {diff.data && (
            <pre className="max-h-[520px] overflow-auto py-2 font-mono text-[11px] leading-[1.55]">
              <div className="w-max min-w-full">
                {diff.data.split("\n").map((line, i) => (
                  <div
                    key={i}
                    className={cx("px-4 whitespace-pre", diffLineClass(line))}
                  >
                    {line || " "}
                  </div>
                ))}
              </div>
            </pre>
          )}
        </Card>
      )}
    </section>
  );
}

function diffLineClass(line: string): string {
  if (line.startsWith("diff --git"))
    return "mt-2 bg-surface-3 font-bold text-ink first:mt-0";
  if (
    line.startsWith("+++") ||
    line.startsWith("---") ||
    line.startsWith("index ")
  )
    return "text-subtle";
  if (line.startsWith("@@")) return "text-accent-text";
  if (line.startsWith("+")) return "bg-work-soft text-work-text";
  if (line.startsWith("-")) return "bg-danger-soft text-danger-text";
  return "text-muted";
}

const eventText: {
  [K in ItemEvent["event"]]: (e: Extract<ItemEvent, { event: K }>) => string;
} = {
  claim: (e) => `Taken by ${e.by}`,
  build_context: () => "Building context",
  start_act: () => "Agent started",
  act_done: () => "Agent finished its turn",
  verify_passed: () => "Checks passed",
  verify_failed: (e) => `Checks failed: ${e.reason}`,
  send_back: (e) => `Sent back by the reviewer: ${e.reason}`,
  approve: (e) => `Approved by ${e.by}${e.note ? `: ${e.note}` : ""}`,
  request_changes: (e) => `${e.by} asked for changes: ${e.note}`,
  reject: (e) => `Rejected by ${e.by}${e.note ? `: ${e.note}` : ""}`,
  merge_succeeded: () => "Merged",
  merge_failed: (e) => `Merge failed: ${e.reason}`,
  limit_hit: (e) => `Limit hit: ${e.reason}`,
  conflict: () => "Another loop touched the same files",
  requeue: () => "Sent back to the queue",
  close: (e) => `Closed: ${e.reason}`,
};

function describe(e: ItemEvent): string {
  return (eventText[e.event] as (e: ItemEvent) => string)(e);
}

function Timeline({ history }: { history: StoredEvent[] }) {
  if (history.length === 0) return null;
  return (
    <section className="flex flex-col gap-2.5">
      <SectionTitle>History</SectionTitle>
      <Card className="flex flex-col gap-0 px-4 py-3">
        {[...history].reverse().map((e, i) => (
          <div key={e.seq ?? i} className="flex items-start gap-3 py-1.5">
            <span className="w-[84px] shrink-0 pt-px font-mono whitespace-nowrap text-[10.5px] text-subtle">
              {clockTime(e.at)}
            </span>
            <Dot tone={stateTones[e.to]} />
            <p className="min-w-0 -mt-[3px] text-[12px] text-ink-2">
              {describe(e.event)}
            </p>
          </div>
        ))}
      </Card>
    </section>
  );
}

function Walls({
  config,
  worktree,
}: {
  config: RepoConfig | null;
  worktree: string | null;
}) {
  return (
    <Card className="flex flex-col gap-3 p-4">
      <div className="flex items-center gap-2">
        <Shield size={14} className="text-accent-text" aria-hidden />
        <p className="text-[12.5px] font-bold text-ink">Walls</p>
      </div>
      {worktree && (
        <Row label="Worktree">
          <span
            className="flex items-center gap-1 truncate font-mono text-[10.5px] text-ink-2"
            title={worktree}
          >
            <GitBranch size={11} aria-hidden />
            {basename(worktree)}
          </span>
        </Row>
      )}
      {config ? (
        <>
          <Row label="Agent">
            {config.harness}
            {config.model ? ` · ${config.model}` : ""}
          </Row>
          <Row label="Can edit">
            <Globs globs={config.edit} empty="Anything" />
          </Row>
          <Row label="Blocked">
            <Globs globs={config.deny} empty="Nothing" tone="danger" />
          </Row>
          <Row label="Network">{config.allow_network ? "Allowed" : "Off"}</Row>
          <Row label="Spend">
            {config.budget_usd_per_item != null
              ? `${usd(config.budget_usd_per_item)} per item`
              : "No limit"}
          </Row>
          <Row label="Time">{config.time_limit_minutes} min per try</Row>
          <Row label="Tries">{config.max_tries}</Row>
        </>
      ) : (
        <p className="text-[11.5px] text-muted">
          This repo has no factory settings.
        </p>
      )}
    </Card>
  );
}

function Row({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1">
      <Label>{label}</Label>
      <div className="text-[12px] text-ink-2">{children}</div>
    </div>
  );
}

function Globs({
  globs,
  empty,
  tone,
}: {
  globs: string[];
  empty: string;
  tone?: Tone;
}) {
  if (globs.length === 0) return <span className="text-muted">{empty}</span>;
  return (
    <span className="flex flex-wrap gap-1">
      {globs.map((g) => (
        <Code key={g} className={tone === "danger" ? "!text-danger-text" : ""}>
          {g}
        </Code>
      ))}
    </span>
  );
}

function Lessons({ repo }: { repo: string }) {
  const lessons = useFactoryLessons(repo);
  const list = lessons.data ?? [];
  return (
    <Card className="flex flex-col gap-2.5 p-4">
      <div className="flex items-center gap-2">
        <Brain size={14} className="text-ask-text" aria-hidden />
        <p className="text-[12.5px] font-bold text-ink">Lessons in context</p>
      </div>
      {list.length === 0 ? (
        <p className="text-[11.5px] text-muted">
          None yet. Every send-back and rejection leaves one for the next loop.
        </p>
      ) : (
        <ul className="flex flex-col gap-2">
          {list.slice(0, 6).map((l) => (
            <li key={l.file} className="text-[11.5px] leading-snug text-ink-2">
              {firstLine(l.text)}
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

function firstLine(text: string): string {
  const line =
    text
      .split("\n")
      .find((l) => l.trim() && !l.startsWith("---") && !/^\w+:/.test(l)) ??
    text;
  return line.replace(/^#+\s*/, "").trim();
}
