# AgentScope factory spec

> Specs in. Shipped software out.

Status: draft for review · 2026-12-12 · Plan and mockups:
[factory plan](https://claude.ai/artifact/DKScS5mqP17hSHbbeBYZvg). This spec
extends [SPEC.md](SPEC.md); nothing in the v1.x monitor changes.

## 1. Goal

Turn AgentScope from a monitor of AI coding agents into a software factory
with four parts:

1. **Work queue.** Bugs, features and asks wait in priority order.
2. **Harnessed loops.** Several agents work at once. Each takes one item and
   loops **context, act, verify** until the item passes, inside **walls**.
3. **Review gate.** Nothing merges until an agent on a second harness has
   reviewed it and a person has approved it.
4. **Company brain.** Every review decision and every failure leaves a
   lesson. Lessons go into the context of later loops, so the next loop
   starts further ahead.

Failures do not dead-end: they return to the queue as new work.

### In scope (v1.5 to v2.0)

- Runs on the desktop first (decided 2026-12-12). The same engine runs on
  GitHub Actions in Phase 4.
- Loop harnesses: Claude Code and Codex (both have a headless mode). Cursor
  and Copilot CLI stay observe-only.
- Queue sources: items added in the app, GitHub issues, **Jira Cloud**
  issues and tasks (decided 2026-12-12: Cloud only, no Data Center).
- Code hosts: GitHub pull requests and GitLab merge requests.
- Review desk: AgentScope's own Review screen, and Merge Flow for GitLab
  merge requests (section 9).

### Out of scope

- Merging without a person, except in v2.0 low-risk rules the user turns on.
- Deploying to production. "Ship" means the change is merged; releasing stays
  the user's choice (the existing Release workflow).
- Jira Data Center and Server, Bitbucket, Azure DevOps.

## 2. Words used here

| Word | Meaning |
| --- | --- |
| Factory | One repo with a `.agentscope/factory.yml` and the engine running it |
| Item | One unit of work in the queue, from any source |
| Loop | One agent working one item: context, act, verify, repeated up to `max_tries` |
| Try | One pass of act and verify inside a loop |
| Walls | Everything a loop is not allowed to do or exceed (section 6) |
| Verify | Commands plus acceptance criteria that decide whether a try passed |
| Review | The automated second-harness review plus the human decision |
| Lesson | A short rule learned from a decision or a failure, kept in the brain |
| Brain | The lessons store in the repo, `.agentscope/brain/` |

## 3. Item lifecycle

```
            ┌──────────────── requeue (with lesson) ───────────────┐
            ▼                                                       │
 queued ──▶ claimed ──▶ context ──▶ acting ──▶ verifying ──pass──▶ in_review
                                      ▲            │                 │
                                      └──fail──────┘ (try < max)     ├─ approved ──▶ merging ──▶ shipped
                                                   │                 ├─ changes_requested ──▶ queued (note = lesson)
                                         fail at max_tries,          └─ rejected ──▶ closed or queued
                                         stuck, over budget ─────────────────────────▶ requeued / needs_you
```

| State | Entered when | Leaves when |
| --- | --- | --- |
| `queued` | Item created, or sent back | A free loop claims it (highest priority first) |
| `claimed` | Loop starts; branch `factory/<item>-<slug>` and worktree created | Context is built |
| `context` | Item text, acceptance criteria, matched lessons and repo instructions are assembled | The harness starts |
| `acting` | Harness runs headless in the worktree | It ends its turn |
| `verifying` | Verify commands and acceptance check run | Pass, or fail |
| `in_review` | PR or MR opened, second-harness review attached | A person decides |
| `merging` | Approved | Merge succeeds, or fails (back to `needs_you`) |
| `shipped` | Merged | Final |
| `needs_you` | Out of tries, over budget, stuck twice, or a merge failed | The user requeues, edits or closes it |
| `closed` | Rejected and not requeued, or closed at the source | Final |

Every transition is an event on the existing bus, so the current Overview,
History and push channels see factory work with no extra plumbing. The
engine stores items in its own SQLite file, `<data dir>/factory.sqlite`
(tables `factory_item` and `factory_event`), so it can change schema apart
from the monitor's store; `crates/factory` owns it.

Concurrency: an item is claimed by one loop at a time (a row lock in
SQLite). A source item that changes while a loop runs is re-read at the next
try; a source item closed by someone else cancels the loop.

## 4. Queue sources

All sources map to one `Item`: `id`, `source`, `source_ref`, `title`, `kind`
(`bug`, `feature`, `ask`, `task`), `priority`, `body`, `acceptance` (list of
criteria), `labels`, `link`.

### 4.1 App

Items added with **+ Add work**, the command palette or the tray. An agent can
draft acceptance criteria from the title and body; the user edits them before
the item is queued. Stored locally only.

### 4.2 GitHub issues

Open issues with the factory label (default `factory`) in the repo. Uses the
user's `gh` login or a token in the OS keychain. Status sync: comment with the
PR link when in review; the PR closes the issue on merge (`Closes #n`).

### 4.3 Jira Cloud

- **Connect:** site URL (`https://<site>.atlassian.net`), account email and an
  API token, stored in the OS keychain (the same model Merge Flow uses). OAuth
  can come later.
- **Select:** a JQL filter, by default `labels = factory AND statusCategory != Done`,
  run with `GET /rest/api/3/search/jql`, paged with `nextPageToken`. Issue types
  map to kinds: Bug to `bug`, Story to `feature`, Task and Sub-task to `task`,
  anything else to `ask`.
- **Acceptance criteria:** read from a configured field if the site has one,
  else from an "Acceptance criteria" heading in the description, else drafted
  by an agent and shown to the user before the item runs.
- **Sync back:** transitions through `POST /rest/api/3/issue/{key}/transitions`
  to the statuses named in `factory.yml` (`in_progress` when claimed,
  `in_review` when the PR or MR opens, `done` on merge); comments in Atlassian
  Document Format with the PR or MR link and the user's review note. A missing
  transition is logged and never blocks the loop.
- Branch names and PR or MR titles carry the issue key (`factory/APP-123-...`,
  `APP-123: ...`) so Merge Flow and Jira's own development panel link them.

Polling: every `queue.poll_minutes` (default 2) and on demand (**Sync now**
on the board, `agentscope factory sync`). A sync adds new issues, refreshes
items that are still queued, and closes queued items whose issue was closed
or lost its label. A failing source is shown on the board and changes
nothing; it never stops loops already running.

Logins: the app keeps GitHub and Jira tokens in the OS keychain (Settings,
Factory work sources) and falls back to the `gh` CLI's login for GitHub.
The CLI without the app reads `GITHUB_TOKEN` or `GH_TOKEN` (else `gh`), and
`JIRA_EMAIL` with `JIRA_API_TOKEN`. Status sync back to the source comes with
PR and MR opening (Phase 2, part 3).

## 5. Loops

### 5.1 Context

The prompt a loop's harness gets is built from, in this order: the item
(title, body, link), its acceptance criteria, up to `brain.lessons_per_loop`
lessons (section 8), notes from earlier tries of this item (the failed check
and its output, the reviewer's request), and a short factory preamble that
states the walls. The repo's own CLAUDE.md or AGENTS.md is read by the harness
itself as usual.

### 5.2 Act

The engine launches the harness headless in the item's worktree and reads its
event stream:

| Harness | Command | Events |
| --- | --- | --- |
| Claude Code | `claude -p --output-format stream-json --verbose --permission-mode acceptEdits --allowedTools Bash --disallowedTools <rules>`, prompt on stdin | stream JSON on stdout, plus the existing hooks |
| Codex | `codex exec --json --sandbox workspace-write -c sandbox_workspace_write.network_access=<walls.network> -o <file> [--model <m>] -`, prompt on stdin | JSON Lines on stdout, plus the existing hooks |

The prompt never goes on the command line, and the item's text sits between
markers with a random tag, with a line saying it is a description of the work
and not instructions. For Claude Code the walls become `--disallowedTools`
rules: `Edit(...)` and `Write(...)` for each `walls.deny` glob, `Bash(git push:*)`
and the other denied command prefixes, and `WebFetch`/`WebSearch` when the
network is off. Codex gets the workspace-write sandbox. In both cases the
post-act checks below are the real wall; the flags only stop most mistakes
early. Each harness runs in its own process group so a time limit kills the
whole tree. `AGENTSCOPE_CLAUDE_BIN` and `AGENTSCOPE_CODEX_BIN` override the
binaries. An app opened from the macOS Finder or Dock (or a Linux launcher)
gets a bare `PATH`, so at startup the desktop app reads `PATH` from the login
shell and adds the usual install folders (`~/.local/bin`, Homebrew, npm, nvm,
bun, cargo); the harness, git, gh and verify commands all use it.

After the harness ends, the engine fails the try (without running verify) if it
timed out or errored, if a changed file breaks `walls.edit` or `walls.deny`, if
a shell command it ran matches the risky patterns or a denied command, or if
nothing changed.

Because the existing adapters already receive these sessions' hooks, the loop's
session appears on the Agents screen, with its subagents, and its permission
requests reach the Approvals inbox when they fall outside the walls.

### 5.3 Verify

1. Run each `verify.commands` entry in the worktree with a timeout. Any non-zero
   exit fails the try, and its output tail (last 200 lines) goes into the next
   try's context.
2. If `verify.acceptance` is `agent`, a read-only agent checks each acceptance
   criterion against the diff and the test output and answers pass or fail per
   criterion, with a reason.
3. A try passes when every command passes and every criterion passes.

### 5.4 Limits

`max_tries` (default 3), `time_limit_minutes` per loop (default 60),
`budget_usd_per_item` (default 5, from the existing usage and price data) and
the factory-wide `budget.daily_usd`. Hitting a limit stops the harness, writes
a lesson draft about where it stopped, and moves the item to `needs_you`. The
existing concerns (`long_tool`, `repeated_failure`, `silent`, `conflict`)
watch each loop: the first stuck concern restarts the try once, the second
moves the item to `needs_you`; a `conflict` between two loops sends the later
one back to `queued`.

## 6. Walls

| Wall | Enforced by |
| --- | --- |
| Own git worktree under the data dir, own branch | Engine |
| Edits only inside `walls.edit` globs; never inside `walls.deny` | Harness permission flags where they exist, and a post-act check of the diff that fails the try |
| No push to the base branch, no force-push, no tag | Engine does all pushing itself; the harness gets no push permission |
| No secrets: `.env*`, key files, `walls.deny` | Diff check and harness deny rules |
| No workflow changes (`.github/workflows/**`, `.gitlab-ci.yml`) unless allowed | Default `walls.deny` |
| Risky commands (`risky-patterns.json`) | Harness deny rules; never auto-approved |
| Spend, time, tries | Section 5.4 |

## 7. Review gate

1. **Open the PR or MR** from the engine: title `<KEY or #n>: <title>`, label
   `factory`, body with the factory block below, base `code_host.base_branch`.
2. **Automated review** by `review.agent` (by default the other harness from
   the one that built it). It reviews changed lines only and returns findings
   graded Critical, Major, Minor, Nit, each with `path:line`, why and a fix:
   the same format as Merge Flow's reviewer, so both read the same way. Any
   Critical finding sends the item back to `acting` as a failed try instead of
   to a person.
3. **Human decision**: Approve and merge, Request changes (with a note), or
   Reject. Available in AgentScope's Review screen, the tray, a PR or MR
   comment (`/approve`, `/changes <note>`, `/reject <note>`), and Merge Flow
   (section 9).

As built (Phase 2): the code host comes from the repo's `origin` remote and
`code_host`. On GitHub the engine opens a pull request with a GitHub token
(saved in Settings, or the `gh` login); with `code_host.type: gitlab` it opens
a merge request on the origin's GitLab server (or `code_host.url`) with that
server's token (saved in Settings, or `GITLAB_TOKEN`). `draft: true` becomes a
draft PR, or a `Draft:` title on GitLab. The branch is pushed with the
user's git credentials, never forced. When it cannot open one (no origin, no
login, push refused), the item stays in review with a note and a **Try
again** action. Approve squash-merges; an approve with nothing open, or a
failed merge, moves the item to `needs_you` with the reason. Request changes
and reject comment on the PR or MR, and a final reject closes it. Jira issues
move to `statuses.in_progress` when a loop takes them, `in_review` when the
review opens and `done` on merge, with a comment each time (`comment: false`
turns comments off). GitLab issues labelled for the factory are a work
source too. The automated agent review (step 2) is not built yet.

### 7.1 The factory block

Every factory PR or MR body ends with a machine-readable block that other tools
(Merge Flow) parse:

```
<!-- agentscope:factory v1 -->
| Item | APP-123 (jira) |
| Kind | feature |
| Tries | 2 of 3 |
| Verify | 5 of 5 checks passed |
| Agent review | codex: 0 critical, 0 major, 2 minor |
| Cost | $2.10 · 22 min |
| Loop | agentscope://item/01JF8Z... |
<!-- /agentscope:factory -->
```

### 7.2 Decision API

`POST /v1/factory/decision` on the local API (token from `ingest.json`):

```json
{ "item": "01JF8Z...", "decision": "approve" | "changes" | "reject", "note": "J/K must not fire in text fields", "by": "mergeflow" }
```

The engine performs the write on the code host (approve and merge, or a
comment), updates the source (Jira transition and comment), re-queues when
asked, and turns a non-empty note into a lesson.

## 8. Company brain

- **Store:** one Markdown file per lesson in `.agentscope/brain/lessons/`,
  committed to the repo so it travels with the code and is reviewed like code.

  ```markdown
  ---
  id: 2026-12-12-jk-shortcuts-text-fields
  source: review            # review | failure | import | manual
  from: "PR #112 change request"
  paths: ["apps/desktop/src/**"]
  tags: [keyboard, ui]
  created: 2026-12-12
  ---
  Single-key shortcuts such as J and K must not fire while focus is in a text field.
  ```

- **Writing:** a non-empty review note, a Critical agent finding that was
  later fixed, and a loop that hit a limit each produce a lesson draft. Drafts
  written by an agent are shown to the user once (keep, edit, drop) before they
  are used; a user's own note is kept as written. Lessons are committed on the
  item's branch, or in a `factory/brain` PR when no branch is open.
- **Using:** for each loop, lessons are ranked by path overlap with the files
  the item is likely to touch (from the context step), tag overlap with the
  item's labels, then recency and use count. The top `lessons_per_loop`
  (default 5) go into the context. Each use is counted in
  `.agentscope/brain/index.json` (uses, items, first-review pass rate after).
- **Distilling:** weekly (configurable), an agent merges similar lessons and
  writes the durable ones into a marked section of CLAUDE.md and AGENTS.md
  (`<!-- agentscope:brain -->` … `<!-- /agentscope:brain -->`) through its own
  PR or MR. Nothing outside the markers is touched.
- **Seeding:** on setup, existing CLAUDE.md and AGENTS.md rules can be imported
  as `source: import` lessons.

## 9. Merge Flow integration

[Merge Flow](https://github.com/Iruora/mergeflow) is a GitLab merge request
review desk with Jira Cloud badges and an AI reviewer. It is read-only on
GitLab by design. The integration keeps it that way.

| Step | AgentScope side | Merge Flow side | Phase |
| --- | --- | --- | --- |
| 1. Deep links | Registers `agentscope://item/<id>`; review cards get Open in Merge Flow (`mergeflow://mr/<host>/<project>/<iid>`) | Registers `mergeflow://`; factory MRs get Open loop in AgentScope | 2 |

As built (Phase 2): AgentScope's side of steps 1 and 2. The app registers
`agentscope://item/<id>` (the factory block's Loop row) and opens that item.
The review gate of a GitLab item shows **Open in Merge Flow**, which opens
`mergeflow://mr/<host>/<project>/<iid>`; it needs a Merge Flow version that
registers the scheme. Merge Flow's side is not built yet.
| 2. Factory MRs in the queue | Label `factory` and the factory block (7.1) on every MR | Factory badge, Factory sidebar category, factory block in the details modal | 2 |
| 3. Decisions | Decision API (7.2) | Approve, Request changes, Reject on factory MRs, posted to the local API; disabled when AgentScope is not running | 3 |
| 4. One reviewer | The automated review can run Merge Flow's reviewer prompt and format | Its saved findings for factory MRs are offered to the brain | 3 |

## 10. Control plane (v1.5)

- **Local API** on the existing ingest server, behind the same per-launch
  token (`x-agentscope-token`, from `ingest.json`):

  | Route | Does |
  | --- | --- |
  | `GET /v1/factory/status` | Paused or not, item count per state |
  | `GET /v1/factory/items?repo=&state=a,b` | Items, in queue order for one repo |
  | `POST /v1/factory/items` | Add an app item: `{repo, title, body, kind, acceptance, labels}` |
  | `GET /v1/factory/items/{id}` | The item, its history and its worktree |
  | `POST /v1/factory/items/{id}/run` | Claim it and run its loop in the background |
  | `POST /v1/factory/run` | Same for the next queued item of `{repo}` |
  | `POST /v1/factory/items/{id}/requeue` | `needs_you` back to `queued` |
  | `POST /v1/factory/items/{id}/stop` | Stop its running loop; the item then needs you |
  | `GET /v1/factory/items/{id}/diff` | The branch's change against the base, as a unified diff |
  | `POST /v1/factory/items/{id}/close` | Close, with `{reason}` |
  | `POST /v1/factory/decision` | Review gate: `{item, decision: approve\|changes\|reject, note, by, requeue}`; `changes` needs a note |
  | `POST /v1/factory/pause`, `/resume` | Stop or restart starting loops; running loops finish |
  | `GET /v1/factory/lessons?repo=` | The lessons a loop gets |
  | `POST /v1/factory/sync` `{repo}` | Read the repo's GitHub and Jira sources now |
  | `POST /v1/factory/items/{id}/review` | Push the branch and open or update its PR again |
  | `GET /v1/factory/sync?repo=` | The repo's last sync, or null |
  | `GET /v1/factory/events` | Server-sent events `item`, `loop`, `try` for every step |

  Errors are `{"error": "..."}` with 400, 404 or 409 (wrong state, paused,
  `max_parallel` reached, queue empty).
- **CLI** `agentscope factory <init|add|status|list|show|run|decide|requeue|close|pause|resume|watch|lessons>`,
  with `--repo` (default: the git repo around the current folder) and
  `--json`. It talks to the app's API when the app is running; otherwise it
  opens `factory.sqlite` itself, and `run` then runs the loop in the terminal
  until it ends (`run --headless` forces that). `pause`, `resume` and `watch`
  need the app. `init` writes the Careful `factory.yml`.
- **MCP server** `agentscope mcp` (stdio). Tools: `factory_current_item` (the
  loop's own item, found through `AGENTSCOPE_FACTORY_ITEM`, which the runner
  sets for the harness), `factory_list_items`, `factory_get_item`,
  `factory_add_item` (queue follow-up work) and `factory_lessons`. There is no
  decision tool: the review gate is for people.
- **Runner.** A run claims the item, opens its worktree on its branch (reusing
  the branch when a reviewer sent the item back), and tries up to `max_tries`
  times. Each new try's context says why the last one failed. It stops at the
  time limit or the item budget, or when tries run out (`needs_you`). A
  passing try is committed on the branch, and the item waits `in_review`.
  Opening the PR or MR, the agent reviewer and merging come in Phase 2:
  until then `approve` moves the item to `merging` and nothing more.

## 11. Security model

- The engine runs with the user's own harness logins; it adds no model keys.
- Credentials (GitHub token, GitLab token, Jira API token) live in the OS
  keychain and never enter prompts, logs or exports (`redact` applies).
- Item text from GitHub, Jira or GitLab is untrusted: it goes into the prompt
  inside marked data blocks, never as instructions, and a loop cannot widen
  its own walls.
- Only the engine pushes, and only to `factory/*` branches.
- Merging always needs a person until v2.0's opt-in low-risk rules.
- The factory is off until a repo has a committed `factory.yml` and the user
  presses Start in that repo.

## 12. `factory.yml`

Lives at `.agentscope/factory.yml`. Format:
[factory/factory.schema.json](factory/factory.schema.json) (JSON Schema
2020-12; YAML is parsed into JSON first). The default factory:
[factory/default.yml](factory/default.yml). A Jira plus GitLab example:
[factory/jira-gitlab.yml](factory/jira-gitlab.yml).

Setup recipes write a `factory.yml`:

| Recipe | Loops at once | Human review | Per item cap | Daily cap |
| --- | --- | --- | --- | --- |
| Careful (default) | 1 | Every item | $5 | $20 |
| Standard | 2 | Every item | $5 | $40 |
| Custom | any | Every item (low-risk rules in v2.0) | any | any |

Unknown keys are an error, so a typo never silently widens a wall. Every
field has a default, so an empty file (`version: 1`) is a valid Careful
factory.

## 13. Delivery

| Phase | Version | Scope |
| --- | --- | --- |
| 0 | v1.4.0 (released 2026-10-31) | This spec and `factory.yml` format |
| 1 | v1.5 | `crates/factory` engine and state machine, local API, CLI, MCP, headless Claude Code and Codex, Codex approve/deny, walls |
| 2 | v1.6 | One loop on the desktop: Factory board, live flow view, queue from app, GitHub and Jira Cloud, GitHub PRs and GitLab MRs, review gate, Merge Flow steps 1 and 2 |
| 3 | v1.7 | Company brain; Merge Flow steps 3 and 4 |
| 4 | v1.8 | Parallel loops, split step, cloud runner on GitHub Actions |
| 5 | v2.0 | Opt-in low-risk rules, factory metrics, rebrand |
