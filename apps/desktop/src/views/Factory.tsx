import {
  CirclePause,
  CirclePlay,
  Factory as FactoryIcon,
  FolderGit2,
  FolderPlus,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  TriangleAlert,
  X,
} from "lucide-react";
import { useState } from "react";

import {
  Button,
  Card,
  Count,
  Dot,
  EmptyState,
  Label,
  Notice,
  PageIntro,
  Pill,
  cx,
  toneSolid,
} from "../components/ui";
import {
  columnLabels,
  columnOf,
  columnTones,
  isRunning,
  itemRef,
  kindTones,
  sourceNames,
  stages,
  stateLabels,
  useAddWork,
  useFactoryItems,
  useFactoryRepos,
  useFactoryStatus,
  useFactorySyncs,
  useInitRepo,
  usePickRepo,
  useRunItem,
  useSetPaused,
  useSyncRepo,
  type Column,
  type StageStatus,
} from "../lib/factory";
import { basename, elapsed } from "../lib/format";
import type { FactoryItem, ItemKind, RepoInfo, SyncReport } from "../lib/types";
import { useNow } from "../lib/useNow";

const columns: Column[] = ["queue", "loops", "review", "shipped"];

/** The factory board: work flows from the queue through loops to review and out. */
export function Factory({ onOpen, onSettings }: { onOpen: (id: string) => void; onSettings: () => void }) {
  const repos = useFactoryRepos();
  const status = useFactoryStatus();
  const [repo, setRepo] = useState<string | null>(null);
  const items = useFactoryItems(repo);
  const pick = usePickRepo();
  const setPaused = useSetPaused();
  const [adding, setAdding] = useState(false);

  const list = repos.data ?? [];
  if (repos.isPending) return null;

  if (list.length === 0) {
    return (
      <div className="flex flex-col gap-6">
        <Intro />
        <EmptyState icon={FactoryIcon} title="Point the factory at a repo">
          <p className="mt-1.5 max-w-[420px] text-[12px] leading-relaxed text-muted">
            Pick a git repo on this computer. Work you add to it runs in its own
            worktree and branch, is checked by your verify commands, and waits
            for you to approve before anything is merged.
          </p>
          <Button
            variant="primary"
            icon={FolderPlus}
            className="mt-5"
            disabled={pick.isPending}
            onClick={() => pick.mutate()}
          >
            Add a repo
          </Button>
          {pick.isError && (
            <p className="mt-2 text-[11px] text-danger-text">
              {pick.error.message}
            </p>
          )}
        </EmptyState>
      </div>
    );
  }

  const paused = status.data?.paused ?? false;
  const shown = repo ? list.filter((r) => r.path === repo) : list;
  const unset = shown.filter((r) => !r.config);
  const byColumn = group(items.data ?? []);
  const waiting = byColumn.review.length;

  return (
    <div className="flex flex-col gap-6">
      <Intro
        actions={
          <>
            <RepoPicker repos={list} value={repo} onChange={setRepo} />
            <Button
              icon={paused ? CirclePlay : CirclePause}
              disabled={setPaused.isPending}
              onClick={() => setPaused.mutate(!paused)}
              title={
                paused
                  ? "Let loops take work from the queue again"
                  : "Running loops finish; no new work starts"
              }
            >
              {paused ? "Resume" : "Pause"}
            </Button>
            <Button
              variant="primary"
              icon={Plus}
              onClick={() => setAdding(true)}
              disabled={list.every((r) => !r.config)}
            >
              Add work
            </Button>
          </>
        }
      />

      {paused && (
        <Notice tone="warn" icon={CirclePause}>
          The factory is paused. Loops that are running will finish, but no new
          work starts until you resume.
        </Notice>
      )}
      {unset.map((r) => (
        <SetUpNotice key={r.path} repo={r} />
      ))}

      <Sources repos={shown.filter((r) => r.config)} onSettings={onSettings} />

      <div className="grid grid-cols-4 gap-3">
        <Kpi label="In queue" value={byColumn.queue.length} tone="neutral" />
        <Kpi
          label="Loops running"
          value={byColumn.loops.length}
          tone="accent"
          live={byColumn.loops.length > 0}
        />
        <Kpi label="Waiting for you" value={waiting} tone="warn" />
        <Kpi label="Shipped" value={byColumn.shipped.length} tone="work" />
      </div>

      <div className="grid min-h-[360px] grid-cols-4 gap-3">
        {columns.map((c) => (
          <section
            key={c}
            className="flex min-w-0 flex-col gap-2 rounded-[14px] bg-surface-2 p-2.5"
          >
            <header className="flex items-center gap-2 px-1 pb-1">
              <Dot
                tone={columnTones[c]}
                pulse={c === "loops" && byColumn.loops.length > 0}
              />
              <h2 className="flex-1 text-[12px] font-bold text-ink">
                {columnLabels[c]}
              </h2>
              <Count tone={byColumn[c].length ? columnTones[c] : undefined}>
                {byColumn[c].length}
              </Count>
            </header>
            {byColumn[c].map((item) => (
              <ItemCard
                key={item.id}
                item={item}
                showRepo={!repo && list.length > 1}
                onOpen={() => onOpen(item.id)}
              />
            ))}
            {byColumn[c].length === 0 && (
              <p className="px-1 py-3 text-center text-[11px] text-subtle">
                {emptyText[c]}
              </p>
            )}
          </section>
        ))}
      </div>

      <div className="flex items-center gap-2 text-[11px] text-subtle">
        <FolderGit2 size={13} aria-hidden />
        {list.length === 1 ? "1 repo" : `${list.length} repos`} in the factory.
        <button
          type="button"
          className="font-semibold text-accent-text hover:underline"
          onClick={() => pick.mutate()}
        >
          Add another
        </button>
        {pick.isError && (
          <span className="text-danger-text">{pick.error.message}</span>
        )}
      </div>

      {adding && (
        <AddWorkDialog
          repos={list.filter((r) => r.config)}
          initial={repo}
          onClose={() => setAdding(false)}
        />
      )}
    </div>
  );
}

const emptyText: Record<Column, string> = {
  queue: "Nothing waiting. Add work to start.",
  loops: "No loop is running.",
  review: "Nothing to review.",
  shipped: "Nothing shipped yet.",
};

function group(items: FactoryItem[]): Record<Column, FactoryItem[]> {
  const out: Record<Column, FactoryItem[]> = {
    queue: [],
    loops: [],
    review: [],
    shipped: [],
  };
  for (const item of items) {
    const c = columnOf[item.state];
    if (c) out[c].push(item);
  }
  out.queue.sort(
    (a, b) =>
      a.priority - b.priority || a.created_at.localeCompare(b.created_at),
  );
  // Items that need a person go first in the review column.
  out.review.sort(
    (a, b) => Number(b.state === "needs_you") - Number(a.state === "needs_you"),
  );
  out.shipped.sort((a, b) => b.updated_at.localeCompare(a.updated_at));
  return out;
}

function Intro({ actions }: { actions?: React.ReactNode }) {
  return (
    <PageIntro
      eyebrow={<Pill tone="accent">Preview</Pill>}
      title="Factory"
      subtitle="Queue work, let agent loops build and verify it, then approve what ships."
      actions={actions}
    />
  );
}

function RepoPicker({
  repos,
  value,
  onChange,
}: {
  repos: RepoInfo[];
  value: string | null;
  onChange: (repo: string | null) => void;
}) {
  if (repos.length < 2) return null;
  return (
    <select
      aria-label="Repo"
      value={value ?? ""}
      onChange={(e) => onChange(e.target.value || null)}
      className="h-[34px] rounded-[9px] border border-line bg-surface px-2.5 text-[12px] font-semibold text-ink-2"
    >
      <option value="">All repos</option>
      {repos.map((r) => (
        <option key={r.path} value={r.path}>
          {r.name}
        </option>
      ))}
    </select>
  );
}

function SetUpNotice({ repo }: { repo: RepoInfo }) {
  const init = useInitRepo();
  if (repo.config_error) {
    return (
      <Notice tone="danger" icon={TriangleAlert}>
        <b>{repo.name}</b>:{" "}
        <code className="font-mono">.agentscope/factory.yml</code> could not be
        read. {repo.config_error}
      </Notice>
    );
  }
  return (
    <Card className="flex items-center gap-3 px-4 py-3">
      <FolderGit2 size={16} className="text-muted" aria-hidden />
      <p className="min-w-0 flex-1 text-[12px] text-ink-2">
        <b>{repo.name}</b> has no factory settings yet. Set it up to write a
        starter{" "}
        <code className="font-mono text-[11px]">.agentscope/factory.yml</code>{" "}
        you can edit and commit.
      </p>
      {init.isError && (
        <span className="text-[11px] text-danger-text">
          {init.error.message}
        </span>
      )}
      <Button
        size="sm"
        variant="primary"
        disabled={init.isPending}
        onClick={() => init.mutate(repo.path)}
      >
        Set up this repo
      </Button>
    </Card>
  );
}

/** Where each repo's work comes from, when it last synced, and Sync now. */
function Sources({ repos, onSettings }: { repos: RepoInfo[]; onSettings: () => void }) {
  const syncs = useFactorySyncs();
  const sync = useSyncRepo();
  const now = useNow(15_000);
  const external = repos.filter((r) => r.config!.sources.some((s) => s !== "App"));
  if (repos.length === 0) return null;
  if (external.length === 0) {
    return (
      <p className="text-[11.5px] text-subtle">
        Work comes from the app only. To take GitHub issues or Jira tickets too, add them under{" "}
        <code className="font-mono">queue.sources</code> in <code className="font-mono">.agentscope/factory.yml</code>.
      </p>
    );
  }
  const last = new Map<string, SyncReport>((syncs.data ?? []).map((r) => [r.repo, r]));
  return (
    <Card className="flex flex-col divide-y divide-line-soft">
      {external.map((repo) => {
        const report = last.get(repo.path);
        const syncing = sync.isPending && sync.variables === repo.path;
        const failed = report?.sources.filter((s) => s.error) ?? [];
        return (
          <div key={repo.path} className="flex items-start gap-3 px-4 py-2.5">
            <FolderGit2 size={14} className="mt-0.5 shrink-0 text-muted" aria-hidden />
            <div className="min-w-0 flex-1">
              <p className="flex flex-wrap items-center gap-x-2 gap-y-1 text-[12px]">
                <b className="text-ink">{repo.name}</b>
                {repo.config!.sources
                  .filter((s) => s !== "App")
                  .map((name) => {
                    const line = report?.sources.find((s) => s.name === name);
                    const tone = !line ? "neutral" : line.error ? "danger" : "work";
                    return (
                      <Pill key={name} tone={tone} icon={line?.error ? TriangleAlert : undefined}>
                        {name}
                        {line && !line.error && line.added > 0 ? ` · ${line.added} new` : ""}
                      </Pill>
                    );
                  })}
                <span className="text-[11px] text-subtle">
                  {report ? `Synced ${elapsed(report.at, now)} ago` : `Checks every ${repo.config!.poll_minutes} min`}
                </span>
              </p>
              {failed.map((s) => (
                <p key={s.name} className="mt-1 text-[11.5px] text-danger-text">
                  {s.name}: {s.error}
                  {/Settings|401|login/.test(s.error ?? "") && (
                    <>
                      {" "}
                      <button type="button" onClick={onSettings} className="font-semibold underline">
                        Open Settings
                      </button>
                    </>
                  )}
                </p>
              ))}
              {sync.isError && sync.variables === repo.path && (
                <p className="mt-1 text-[11.5px] text-danger-text">{sync.error.message}</p>
              )}
            </div>
            <Button
              size="sm"
              icon={RefreshCw}
              disabled={syncing}
              className={syncing ? "[&_svg]:animate-spin" : ""}
              onClick={() => sync.mutate(repo.path)}
            >
              Sync now
            </Button>
          </div>
        );
      })}
    </Card>
  );
}

function Kpi({
  label,
  value,
  tone,
  live,
}: {
  label: string;
  value: number;
  tone: "neutral" | "accent" | "warn" | "work";
  live?: boolean;
}) {
  return (
    <Card className="relative overflow-hidden px-4 py-3">
      <span
        aria-hidden
        className={cx("absolute inset-y-0 left-0 w-1", toneSolid[tone])}
      />
      <Label>{label}</Label>
      <p className="mt-1 flex items-center gap-2 text-[24px] leading-none font-bold text-ink">
        {value}
        {live && <Dot tone="accent" pulse />}
      </p>
    </Card>
  );
}

function ItemCard({
  item,
  showRepo,
  onOpen,
}: {
  item: FactoryItem;
  showRepo: boolean;
  onOpen: () => void;
}) {
  const run = useRunItem();
  const now = useNow(isRunning(item.state) ? 1000 : 30_000);
  const running = isRunning(item.state);
  const s = stages(item.state);

  return (
    <div
      role="button"
      tabIndex={0}
      onClick={onOpen}
      onKeyDown={(e) =>
        (e.key === "Enter" || e.key === " ") && (e.preventDefault(), onOpen())
      }
      className={cx(
        "flex cursor-pointer flex-col gap-2 rounded-[11px] border bg-surface p-3 text-left shadow-card transition-colors hover:border-accent/50",
        item.state === "needs_you"
          ? "border-danger/40"
          : item.state === "in_review"
            ? "border-warn/40"
            : "border-line",
      )}
    >
      <div className="flex items-center gap-1.5">
        <Pill tone={kindTones[item.kind]}>{item.kind}</Pill>
        <span className="truncate font-mono text-[10px] text-subtle" title={`${sourceNames[item.source]} ${item.source_ref}`}>
          {item.source !== "app" && `${sourceNames[item.source]} `}
          {itemRef(item)}
        </span>
        <span className="ml-auto text-[10px] text-subtle">
          {elapsed(item.updated_at, now)}
        </span>
      </div>
      <p className="line-clamp-2 text-[12.5px] leading-snug font-semibold text-ink">
        {item.title}
      </p>
      {showRepo && (
        <p className="truncate text-[10.5px] text-muted">
          {basename(item.repo)}
        </p>
      )}

      {running && (
        <div className="flex flex-col gap-1">
          <div className="grid grid-cols-3 gap-1">
            <StageBar status={s.context} />
            <StageBar status={s.act} />
            <StageBar status={s.verify} />
          </div>
          <p className="flex items-center justify-between text-[10px] text-muted">
            <span>{stateLabels[item.state]}</span>
            {item.tries > 0 && <span>Try {item.tries}</span>}
          </p>
        </div>
      )}

      {item.state === "queued" && (
        <div className="flex items-center gap-2">
          {item.tries > 0 && (
            <Pill tone="neutral" icon={RotateCcw}>
              Sent back
            </Pill>
          )}
          <Button
            size="sm"
            icon={Play}
            className="ml-auto"
            disabled={run.isPending}
            onClick={(e) => {
              e.stopPropagation();
              run.mutate({ id: item.id });
            }}
          >
            Run now
          </Button>
        </div>
      )}
      {run.isError && (
        <p className="text-[10.5px] text-danger-text">{run.error.message}</p>
      )}

      {item.state === "in_review" && (
        <div className="flex items-center gap-2">
          <Pill tone="warn">Ready for review</Pill>
          {item.review_url && (
            <span className="truncate text-[10.5px] font-semibold text-accent-text">
              PR #{item.review_url.match(/\/pull\/(\d+)/)?.[1] ?? ""}
            </span>
          )}
          {item.review_note && !item.review_url && (
            <span className="truncate text-[10.5px] text-subtle" title={item.review_note}>
              No PR yet
            </span>
          )}
        </div>
      )}
      {item.state === "needs_you" && (
        <Pill tone="danger" icon={TriangleAlert} className="self-start">
          Needs you
        </Pill>
      )}
      {(item.state === "merging" || item.state === "shipped") && (
        <Pill tone="work" className="self-start">
          {stateLabels[item.state]}
        </Pill>
      )}
    </div>
  );
}

function StageBar({ status }: { status: StageStatus }) {
  return (
    <span className="relative h-1.5 overflow-hidden rounded-full bg-surface-3">
      {status === "done" && <span className="absolute inset-0 bg-work" />}
      {status === "running" && (
        <span className="animate-live absolute inset-y-0 left-0 w-2/3 rounded-full bg-accent" />
      )}
    </span>
  );
}

const kinds: ItemKind[] = ["feature", "bug", "task", "ask"];

function AddWorkDialog({
  repos,
  initial,
  onClose,
}: {
  repos: RepoInfo[];
  initial: string | null;
  onClose: () => void;
}) {
  const add = useAddWork();
  const [repo, setRepo] = useState(
    initial && repos.some((r) => r.path === initial)
      ? initial
      : (repos[0]?.path ?? ""),
  );
  const [title, setTitle] = useState("");
  const [kind, setKind] = useState<ItemKind>("feature");
  const [body, setBody] = useState("");
  const [acceptance, setAcceptance] = useState("");
  const [labels, setLabels] = useState("");

  const lines = (text: string) =>
    text
      .split("\n")
      .map((l) => l.replace(/^\s*[-*]\s*/, "").trim())
      .filter(Boolean);

  const submit = () =>
    add.mutate(
      {
        repo,
        title: title.trim(),
        body: body.trim(),
        kind,
        acceptance: lines(acceptance),
        labels: labels
          .split(",")
          .map((l) => l.trim())
          .filter(Boolean),
        link: null,
      },
      { onSuccess: onClose },
    );

  const field =
    "w-full rounded-[9px] border border-line bg-surface px-3 py-2 text-[12.5px] text-ink placeholder:text-subtle";

  return (
    <div
      className="animate-fade fixed inset-0 z-50 grid place-items-center bg-(--scrim) p-6"
      onClick={onClose}
    >
      <form
        role="dialog"
        aria-label="Add work"
        onClick={(e) => e.stopPropagation()}
        onSubmit={(e) => {
          e.preventDefault();
          if (title.trim() && repo) submit();
        }}
        className="animate-pop flex w-full max-w-[520px] flex-col gap-4 rounded-2xl bg-surface p-6 shadow-pop"
      >
        <header className="flex items-center justify-between">
          <h2 className="text-[16px] font-bold text-ink">Add work</h2>
          <button
            type="button"
            aria-label="Close"
            onClick={onClose}
            className="text-muted hover:text-ink"
          >
            <X size={16} aria-hidden />
          </button>
        </header>

        {repos.length > 1 && (
          <label className="flex flex-col gap-1.5">
            <Label>Repo</Label>
            <select
              value={repo}
              onChange={(e) => setRepo(e.target.value)}
              className={field}
            >
              {repos.map((r) => (
                <option key={r.path} value={r.path}>
                  {r.name}
                </option>
              ))}
            </select>
          </label>
        )}

        <label className="flex flex-col gap-1.5">
          <Label>Title</Label>
          <input
            autoFocus
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="Export sessions as CSV"
            className={field}
          />
        </label>

        <div className="flex flex-col gap-1.5">
          <Label>Kind</Label>
          <div className="flex gap-1.5">
            {kinds.map((k) => (
              <button
                key={k}
                type="button"
                aria-pressed={kind === k}
                onClick={() => setKind(k)}
                className={cx(
                  "h-7 rounded-full border px-3 text-[11px] font-semibold capitalize transition-colors",
                  kind === k
                    ? "border-accent bg-accent-soft text-accent-text"
                    : "border-line text-muted hover:bg-surface-2",
                )}
              >
                {k}
              </button>
            ))}
          </div>
        </div>

        <label className="flex flex-col gap-1.5">
          <Label>What to do</Label>
          <textarea
            rows={4}
            value={body}
            onChange={(e) => setBody(e.target.value)}
            placeholder="Describe the change, where it lives and anything the agent should know."
            className={field}
          />
        </label>

        <label className="flex flex-col gap-1.5">
          <Label>Done when (one per line)</Label>
          <textarea
            rows={3}
            value={acceptance}
            onChange={(e) => setAcceptance(e.target.value)}
            placeholder={
              "The History view has an Export CSV button\nThe file has one row per session"
            }
            className={field}
          />
        </label>

        <label className="flex flex-col gap-1.5">
          <Label>Labels (comma separated)</Label>
          <input
            value={labels}
            onChange={(e) => setLabels(e.target.value)}
            placeholder="ui, p1"
            className={field}
          />
        </label>

        {add.isError && (
          <p className="text-[11.5px] text-danger-text">{add.error.message}</p>
        )}

        <footer className="flex justify-end gap-2">
          <Button onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            type="submit"
            icon={Plus}
            disabled={!title.trim() || !repo || add.isPending}
          >
            Add to queue
          </Button>
        </footer>
      </form>
    </div>
  );
}
