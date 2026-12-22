# Turncache

A Rust terminal agent for Unix. New command output is visible for one turn. Repeated fragments can stay in a small working set. Keep a few lines, pipe an old result into a new command, or rerun a command and show only the changes.

## Start

Build with stable Rust. The terminal runs locally without a provider until you send a model request.

```sh
cargo install --path . --locked
turncache
```

Try these in a Git working tree. Enter each line at the prompt.

```text
/exec quiet git status
/logs r1
/exec wc -l "$r1"
/history
```

## Subscriptions

Run `turncache login` to open ChatGPT in your browser. Grant plan access and launch `turncache`. The interactive terminal uses your saved ChatGPT login unless you specify a provider or endpoint. It selects the first visible model in your account catalog unless you set `--model` or `TURNCACHE_MODEL`. Use `/model` to switch, `turncache models` to list IDs, or `turncache login --no-browser` for a manual sign-in link. For one-shot ChatGPT tasks specify `--provider chatgpt`. Turncache sends streaming Responses requests directly to OpenAI. It uses its own OAuth registration and saves credentials in `~/.local/share/turncache/auth.json` with owner-only permissions. Commands running as you can read this file.

For Claude, install Claude Code, run `claude auth login` with a subscription and start `turncache --provider claude`. Each turn starts Claude Code in print mode with tools disabled. The reply appears after completion.

Subscription modes ignore `TURNCACHE_API_KEY` and reject custom endpoints. Check your plan’s spending settings. Providers may use additional credits when included usage runs out.

## HTTP servers

Without a selected provider or saved interactive login, Turncache uses Responses at `http://127.0.0.1:11434/v1/responses`. Set the full URL with `/endpoint URL` or `--endpoint`. URLs ending in `/chat/completions` select Chat Completions. Set the model with `/model NAME`, `--model` or `TURNCACHE_MODEL`. Pass a task argument to print the final answer to stdout.

```sh
turncache --model "$TURNCACHE_MODEL" 'Inspect the working tree and summarize the changes.'
```

Remote URLs require HTTPS. The configured remote endpoint receives the bearer token from `TURNCACHE_API_KEY` when set. Check the destination before switching endpoints. Loopback endpoints receive no bearer token. A model must follow the command protocol and can still give an incorrect answer.

**Commands run as your operating system user.** The default ASK mode prompts before execution, reads, replacements and workflow updates. Use `--autonomous` only inside a trusted, isolated environment. AUTO permits the model to run arbitrary commands, change files and persist workflows without confirmation. There is no sandbox. Shell processes inherit the environment except for the API key and Bash startup variable. Keep secrets out of the environment, tasks, commands, logs and saved sessions.

## Terminal

Type `/` to filter commands as you type. Up and Down select a match, Tab fills the input and Enter chooses it. Ctrl+A selects the draft. Ctrl+U clears it. Esc clears idle input. Outside the menu, Up and Down recall history. Alt+Enter inserts a newline. Page Up and Page Down scroll. Left at the start of the input or Ctrl+P opens recent chats grouped by project. Right or Esc closes the panel. Use + and - to resize, Space to fold a project and Enter to open a chat. Esc cancels an active request or foreground command. During a response, submit an instruction to steer the next model call. Slash commands wait until the task ends. In a review, press 1 to allow or 2 to decline. With a draft open, use the arrows and Enter to allow.

| Command | Purpose |
| --- | --- |
| `/login`, `/model` | Connect ChatGPT or select a model |
| `/status`, `/usage` | Show session details or cumulative token usage |
| `/exec COMMAND` | Run an agent action locally without calling a model |
| `/history`, `/history r1`, `/logs r1:5-12`, `/memory` | Inspect results, a full command, snapshot lines or pinned memory |
| `/jobs`, `/stop j1` | View or stop a background process group |
| `/save NAME`, `/sessions`, `/resume NAME` | Create a named snapshot, browse sessions or restore one |
| `/workflows`, `/workflows NAME` | List or inspect reusable command sequences |
| `/new` or `/clear`, `/quit` or `/exit` | Reset the session or exit |

## Session metrics

`/usage` shows session totals. `/metrics` shows exact counts, timing and the build revision. The footer abbreviates thousands and millions. Cache hit rate is cached input divided by total input across measured calls. Missing usage is marked as partial. Claude input includes separate cache reads and writes.

The instructions and task come first, followed by pinned memory and a paged catalog. Expiring pins use a fixed expiration turn in model requests. The current turn and transient outputs come later. `shared_prefix_bytes` counts consecutive matching UTF-8 bytes of instructions and user context compared with the previous call to the same destination and model. The first call scores zero. Compare it with `instruction_bytes` plus `context_bytes`. These local measurements exclude provider framing. Only provider-reported `cached_tokens` count toward the cache hit rate.

Each interactive or one-shot session creates an owner-only file in `~/.local/share/turncache/.metrics/*.jsonl`. A new or resumed session starts fresh. Logs stay local and persist until removed. They exclude prompts, command text, output, workspace paths and endpoint URLs.

- `start` records Unix time in milliseconds, package version, Git revision at build time, retention mode and resume status. Modified source builds use `-dirty`. Builds without Git metadata use `unversioned`.
- `call` records the provider, model ID when available, autonomous mode, elapsed milliseconds, user context bytes, success and token counts. A call is an HTTP inference attempt or a Claude print invocation.
- `end` records elapsed session time including idle time, model time, failed calls, missing usage, shell and JS launches, replays, explicit recalls and model-issued workflow updates. A forced exit can leave a log without this record.

## Agent protocol

Reply with a Bash command or a built-in in plain text. Each shell starts in the working directory. Use `run` to escape a built-in name. Each completed command gets an ID, exit code, elapsed time, byte and line counts. Bash receives read-only snapshot paths as `$r1`, `$r2`, and so on. Stdout and stderr are combined.

| Action | Effect |
| --- | --- |
| `catalog r17` | Return the eight-entry page containing an older snapshot, without its output |
| `quiet cargo test` | Save output and return metadata only |
| `remember r1:5-8 --ttl 2` | Pin inclusive lines for the next two model calls. Omit TTL for session memory |
| `note Check imports`, `forget m1` | Add or remove a memory entry |
| `recall r1:5-8` | Return original lines for one turn. A bare ID selects the whole snapshot |
| `again r1`, `again r1 s/old/new/` | Rerun, optionally replacing one unique literal. Other punctuation delimiters work |
| `delta r1`, `again r1 --delta` | Rerun and return a unified diff. The new ID holds the full result |
| `let target=src/lib.rs` | Set a literal session variable for later commands such as `wc -l "$target"` |
| `bg cargo build`, `await j1` | Run in the background. Completion adds a result to the catalog. Await returns the output |
| `read src/lib.rs` | Snapshot a regular workspace file for editing |
| `answer TEXT` | Finish a task |

To edit a file captured with `read`, specify its original lines. Turncache checks the file contents again before replacing it. The check and rename are separate operations. Avoid concurrent writers. The replacement includes the newline before the closing delimiter.

```sh
replace r1:2-3 <<'END'
use std::io;
END
```

## Batches and workflows

The prompt carries up to 16 recent catalog entries. Older IDs still work with `catalog`, `recall`, `again` and shell variables. Failures outside the window from the current step appear in `archived_errors`. Use `/history` for the full list.

When the same small text appears twice among 32 recent eligible outputs or recalls, Turncache keeps its latest source and text for up to three more model calls. The working set uses at most 4 KiB of serialized entries and evicts the oldest first. Quiet commands and diffs do not populate it automatically. Pinning a range excludes its source snapshot from automatic retention. This temporary set ends at the final answer or session restore. Use `remember` for durable choices.

A batch runs one action per line in order, within one model turn. Each command has its own output. Nonzero exits allow subsequent steps to run. Use Bash `&&` within a step for conditional execution.

```sh
batch
quiet git diff
wc -l "$r1"
git diff --check
```

Use `parallel` for 2–8 independent Bash, `quiet` or `js` lines. ASK mode requests every approval before starting the group. Processes share a directory and can read earlier snapshots. They cannot depend on other results in the group. Results get IDs in input order after the group finishes. Esc stops active processes and captures available output.

```sh
parallel
git diff --stat
git status --short
quiet cargo check --locked
```

To create or revise a workspace workflow, send its name and body together. Call it with `workflow review`. Use `rollback review 1` to append a copy of revision 1. Workflows cannot nest or contain multiline actions. They run only when invoked.

```sh
improve review
git diff --stat
git diff --check
```

Optional `js` requires a working Node.js on PATH. It runs one ES module and provides a synchronous Bash helper. A failed command throws. The whole program has one result ID.

```js
js console.log(['git status --short', 'git diff --stat'].map(sh).join('\n'))
```

## Storage and limits

Interactive sessions automatically save to private `auto-*` directories under `~/.local/share/turncache`. Use Ctrl+P or `/sessions` and `/resume NAME`. Opening a chat immediately switches to its working directory for subsequent commands. Resuming starts a separate save on the next task. Received streaming answer text can be recovered as an incomplete message. Background processes do not resume. One-shot tasks do not autosave.

Autosaves persist until manually removed. Temporary snapshots are cleaned up on normal exit. Forgetting a pin leaves its source available. Saves include command history, output, variables and conversation in plaintext under `~/.local/share/turncache`. Use a new name for each manual save and finish jobs first. Workflow revisions persist separately under the same root and are scoped by working directory.

Text and selected ranges are limited to 4 MiB. Use quiet mode for larger logs. The original bytes get a result ID before display processing. On a size, UTF-8 or diff error, inspect `display_error` and use a smaller range or a shell tool on `"$r1"`. Signals are recorded with their number and exit status 128 plus that number. Line ranges use a sparse offset index every 256 lines, rebuilt on restore. Shell commands have no timeout. The model call limit defaults to 20 per task. Use `--full` for an output-retention comparison. Context bytes measure the user message, not provider charges.

```sh
cargo test --locked
cargo test --locked compare_identical_twelve_step_trace -- --nocapture
```

HTTP integration tests require loopback access. JavaScript tests require Node when installed.

## License

[MIT + NO CLAUDE (MITNC-1.0)](LICENSE). See the [original license](https://github.com/the-shop/mitnc) for background.
