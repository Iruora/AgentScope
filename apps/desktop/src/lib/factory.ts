// The software factory board: queries, mutations and display helpers.

import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";

import { commands, events } from "../bindings";
import type { Tone } from "../components/ui";
import type {
  AddRequest,
  DecisionRequest,
  FactoryItem,
  ItemKind,
  ItemState,
} from "./types";

async function unwrap<T>(
  result: Promise<
    { status: "ok"; data: T } | { status: "error"; error: string }
  >,
): Promise<T> {
  const r = await result;
  if (r.status === "error") throw new Error(r.error);
  return r.data;
}

const root = ["factory"] as const;

/** Refetches the board whenever an item changes or a loop does something. */
export function useFactoryUpdates() {
  const queryClient = useQueryClient();
  useEffect(() => {
    const unlisten = events.factoryChanged.listen(() => {
      void queryClient.invalidateQueries({ queryKey: root });
    });
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [queryClient]);
}

/** Calls `open` with an item id when an `agentscope://item/<id>` link arrives. */
export function useOpenItemRequests(open: (itemId: string) => void) {
  useEffect(() => {
    const unlisten = events.openFactoryItem.listen((e) => open(e.payload.itemId));
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [open]);
}

export function useFactoryRepos() {
  return useQuery({
    queryKey: [...root, "repos"],
    queryFn: () => commands.factoryRepos(),
  });
}

export function useFactoryStatus() {
  return useQuery({
    queryKey: [...root, "status"],
    queryFn: () => unwrap(commands.factoryStatus()),
  });
}

/** Items of one repo, or of every repo when `repo` is null. */
export function useFactoryItems(repo: string | null) {
  return useQuery({
    queryKey: [...root, "items", repo],
    queryFn: () => unwrap(commands.factoryItems(repo, false)),
  });
}

export function useFactoryItem(id: string) {
  return useQuery({
    queryKey: [...root, "item", id],
    queryFn: () => unwrap(commands.factoryItem(id)),
  });
}

export function useFactoryDiff(id: string, enabled: boolean) {
  return useQuery({
    queryKey: [...root, "diff", id],
    queryFn: () => unwrap(commands.factoryDiff(id)),
    enabled,
  });
}

export function useFactoryLessons(repo: string | null) {
  return useQuery({
    queryKey: [...root, "lessons", repo],
    queryFn: () => unwrap(commands.factoryLessons(repo!)),
    enabled: repo != null,
  });
}

/** The last source sync of each repo; the app polls on its own. */
export function useFactorySyncs() {
  return useQuery({
    queryKey: [...root, "syncs"],
    queryFn: () => commands.factorySyncs(),
    refetchInterval: 30_000,
  });
}

export function useSourceLogins() {
  return useQuery({ queryKey: [...root, "logins"], queryFn: () => commands.factorySourceLogins() });
}

/** One mutation that refreshes the board when it settles. */
function useFactoryMutation<A, R>(fn: (args: A) => Promise<R>) {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: fn,
    onSettled: () => void queryClient.invalidateQueries({ queryKey: root }),
  });
}

export const useAddWork = () =>
  useFactoryMutation((req: AddRequest) => unwrap(commands.factoryAdd(req)));
export const useRunItem = () =>
  useFactoryMutation((args: { id?: string; repo?: string }) =>
    unwrap(commands.factoryRun(args.id ?? null, args.repo ?? null)),
  );
export const useStopItem = () =>
  useFactoryMutation((id: string) => unwrap(commands.factoryStop(id)));
export const useDecide = () =>
  useFactoryMutation((req: DecisionRequest) =>
    unwrap(commands.factoryDecide(req)),
  );
export const useRequeue = () =>
  useFactoryMutation((id: string) => unwrap(commands.factoryRequeue(id)));
export const useCloseItem = () =>
  useFactoryMutation((id: string) => unwrap(commands.factoryClose(id)));
export const usePickRepo = () =>
  useFactoryMutation(() => unwrap(commands.factoryPickRepo()));
export const useInitRepo = () =>
  useFactoryMutation((path: string) => unwrap(commands.factoryInitRepo(path)));
export const useRemoveRepo = () =>
  useFactoryMutation((path: string) =>
    unwrap(commands.factoryRemoveRepo(path)),
  );
export const useOpenReview = () => useFactoryMutation((id: string) => unwrap(commands.factoryOpenReview(id)));
export const useSyncRepo = () => useFactoryMutation((repo: string) => unwrap(commands.factorySync(repo)));
export const useSetGithubToken = () =>
  useFactoryMutation((token: string) => unwrap(commands.factorySetGithubToken(token)));
export const useSetJiraLogin = () =>
  useFactoryMutation((a: { site: string; email: string; token: string }) =>
    unwrap(commands.factorySetJiraLogin(a.site, a.email, a.token)),
  );
export const useRemoveJiraLogin = () =>
  useFactoryMutation((site: string) => unwrap(commands.factoryRemoveJiraLogin(site)));
export const useSetGitlabLogin = () =>
  useFactoryMutation((a: { server: string; token: string }) =>
    unwrap(commands.factorySetGitlabLogin(a.server, a.token)),
  );
export const useRemoveGitlabLogin = () =>
  useFactoryMutation((server: string) => unwrap(commands.factoryRemoveGitlabLogin(server)));
export const useSetPaused = () =>
  useFactoryMutation((paused: boolean) =>
    unwrap(commands.factorySetPaused(paused)),
  );

/** The board's columns, left to right. */
export type Column = "queue" | "loops" | "review" | "shipped";

export const columnOf: Record<ItemState, Column | null> = {
  queued: "queue",
  claimed: "loops",
  context: "loops",
  acting: "loops",
  verifying: "loops",
  in_review: "review",
  needs_you: "review",
  merging: "shipped",
  shipped: "shipped",
  closed: null,
};

export const columnLabels: Record<Column, string> = {
  queue: "Queue",
  loops: "Loops",
  review: "Review",
  shipped: "Shipped",
};

export const columnTones: Record<Column, Tone> = {
  queue: "neutral",
  loops: "accent",
  review: "warn",
  shipped: "work",
};

export const stateLabels: Record<ItemState, string> = {
  queued: "Queued",
  claimed: "Starting",
  context: "Building context",
  acting: "Working",
  verifying: "Verifying",
  in_review: "Ready for review",
  merging: "Approved",
  shipped: "Shipped",
  needs_you: "Needs you",
  closed: "Closed",
};

export const kindTones: Record<ItemKind, Tone> = {
  bug: "danger",
  feature: "accent",
  ask: "ask",
  task: "neutral",
};

export const isRunning = (s: ItemState) =>
  s === "claimed" || s === "context" || s === "acting" || s === "verifying";

/** Which of the three loop stages an item is in, and how far each has got. */
export type StageStatus = "waiting" | "running" | "done";

export function stages(
  state: ItemState,
): Record<"context" | "act" | "verify", StageStatus> {
  const order = ["context", "act", "verify"] as const;
  const at: Record<ItemState, number> = {
    queued: -1,
    claimed: 0,
    context: 0,
    acting: 1,
    verifying: 2,
    in_review: 3,
    merging: 3,
    shipped: 3,
    needs_you: -1,
    closed: -1,
  };
  const i = at[state];
  return Object.fromEntries(
    order.map((s, n) => [s, n < i ? "done" : n === i ? "running" : "waiting"]),
  ) as Record<(typeof order)[number], StageStatus>;
}

/** The short reference shown on cards: the issue number or key, or the end of the id. */
export function itemRef(item: FactoryItem): string {
  if (item.source === "app") return `#${item.id.slice(-4)}`;
  if (item.source === "github" || item.source === "gitlab") {
    const n = item.source_ref.lastIndexOf("#");
    return n >= 0 ? item.source_ref.slice(n) : item.source_ref;
  }
  return item.source_ref;
}

/** A pull or merge request link, with its short label and Merge Flow link. */
export interface ReviewLink {
  kind: "pr" | "mr";
  number: string;
  /** "Pull request #12" or "Merge request !12". */
  label: string;
  /** "PR #12" or "MR !12", for cards. */
  short: string;
  /** `mergeflow://mr/<host>/<project>/<iid>` for GitLab merge requests. */
  mergeflow: string | null;
}

export function reviewLink(url: string | null | undefined): ReviewLink | null {
  if (!url) return null;
  const mr = url.match(/^https?:\/\/([^/]+)\/(.+?)\/-\/merge_requests\/(\d+)/);
  if (mr) {
    const [, host, project, iid] = mr;
    return {
      kind: "mr",
      number: iid,
      label: `Merge request !${iid}`,
      short: `MR !${iid}`,
      mergeflow: `mergeflow://mr/${host}/${project}/${iid}`,
    };
  }
  const n = url.match(/\/pull\/(\d+)/)?.[1] ?? "";
  return {
    kind: "pr",
    number: n,
    label: n ? `Pull request #${n}` : "Pull request",
    short: n ? `PR #${n}` : "PR",
    mergeflow: null,
  };
}

/**
 * Opens a web or Merge Flow link in the system browser or app. Links with
 * target=_blank do nothing inside the app window, so every outside link
 * goes through here.
 */
export async function openExternal(url: string): Promise<void> {
  const r = await commands.openExternal(url);
  if (r.status === "error") throw new Error(r.error);
}

export const sourceNames: Record<FactoryItem["source"], string> = {
  app: "App",
  github: "GitHub",
  gitlab: "GitLab",
  jira: "Jira",
};
