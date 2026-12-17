# Contributing to Incline

There are three ways in: ask for something, report a bug, or build
something. The first two need no git, Rust or agent.

Who decides, who leads which area, and how the lanes work is in
[ROLES.md](ROLES.md).

## 1. Ask for something

Open an issue with the **Spec** form and say what you want in plain words.
The form asks for:

- what it should do
- who needs it, and where it fits in their work
- what goes in and what comes out
- why: the geology or engineering reason
- where any maths comes from (a paper, a textbook, a public standard)
- how we'd know it works, with numbers

The last one matters most. A small synthetic case with a known answer lets
anyone check the result, whoever or whatever wrote the code. Don't put
real site data in an issue.

A maintainer or the area lead reads the spec, asks questions in the issue
and, if it is approved, adds the `approved` label. Only approved specs get
built, and the PR that builds one saves it in
[docs/specs/](docs/specs/README.md).

A worked example:

> **What it should do.** Colour a surface by slope angle, in degrees from
> horizontal, with a legend.
>
> **Who needs it.** Engineers checking pit walls and roads, surveyors
> checking a pickup, anyone looking for steep ground on a surface.
>
> **What goes in.** One surface. Colour bands in degrees, by default 0,
> 10, 20, 30, 40, 50, 60 and 90.
>
> **What comes out.** The surface drawn with each triangle coloured by its
> band, a legend, and the surface area in each band.
>
> **Why.** Steep ground shows up at a glance, without cutting sections.
>
> **Maths.** A triangle's slope is the angle between its upward unit
> normal and vertical: the arccosine of the normal's vertical component.
> Standard vector geometry.
>
> **How we'd know it works.** A flat surface shows 0° everywhere. A plane
> rising 1 m in 10 m shows 5.7°. A square pyramid 10 m high on a 20 m by
> 20 m base shows 45° on all four faces, and the 40 to 50° band holds
> 565.7 m², the whole surface.

## 2. Found a bug

Open an issue with the **Bug** form: what you did, what you expected,
what happened, and which platform and version. If a file shows the bug,
attach a small synthetic one, never real site data.

## 3. Build something

### Toolchain

- Rust through [rustup](https://rustup.rs). The repository pins nightly in
  `rust-toolchain.toml`, and rustup installs it on the first build.
  `.cargo/config.toml` sets `build-std`, so the first build also compiles
  `std` and takes a while.
- Linux: `clang` and `mold` (the linker), plus `libgtk-3-dev` and
  `libxkbcommon-dev`, as CI installs them.
- Web: [trunk](https://trunkrs.dev). `trunk serve` builds and serves the
  browser version.

### Fork and clone

Fork the repository on GitHub, then:

```bash
git clone https://github.com/<your-user>/Incline-Design.git
cd Incline-Design
git remote add upstream https://github.com/Incline-Developers/Incline-Design.git
```

### Set up your agent

Any agent and any model, hosted or run locally. The shared rules are in
[AGENTS.md](AGENTS.md). The agent tool reads that file, not the model, so
the setup is the same either way.

**Claude Code, worked through.** Run `claude` in the clone. Claude Code
reads `CLAUDE.md`, and ours holds one line, `@AGENTS.md`, which imports
the shared rules. There is nothing to set. To check, ask it what
AGENTS.md says about translation ids; it should answer from the file.
Your own preferences go in `CLAUDE.local.md` at the root, which git
ignores.

Other tools:

| Tool        | How it reads AGENTS.md                                                                    |
| ----------- | ----------------------------------------------------------------------------------------- |
| Codex       | Reads `AGENTS.md` by itself.                                                              |
| Antigravity CLI | `agy` reads `AGENTS.md` by itself. It replaced Gemini CLI for free Google accounts in June 2026. |
| Gemini CLI  | Reads `GEMINI.md` by default. Set `"context": { "fileName": ["AGENTS.md"] }` in `.gemini/settings.json` in your home folder. |
| Qwen Code   | Reads `AGENTS.md` by itself, beside `QWEN.md`.                                            |
| Aider       | `aider --read AGENTS.md`, or `read: AGENTS.md` in `.aider.conf.yml`.                      |
| Others      | Most read `AGENTS.md`. If yours doesn't, point its rules or context setting at it.        |

Local models: serve the model with Ollama, llama.cpp or similar and point
the tool at it (for example `aider --model ollama_chat/<model>`, Codex
with `--oss`, Qwen Code through its OpenAI-compatible base URL). Small
local models follow long rule files less well, which is one reason
AGENTS.md is capped at 10 KB.

Personal setups go in your tool's own local file, such as
`CLAUDE.local.md`. Git also ignores `AGENTS.local.md`, but no tool reads
it by itself: point yours at it if you use one. Keep tool files and
settings out of your commits: if git doesn't ignore one already, list it
in `.git/info/exclude`, not in `.gitignore`.

### The loop

1. Start from an approved Spec issue, or a Bug issue for a fix. You can
   look into a bug and try a fix first, but the PR needs its issue. Docs,
   translations and changes to AGENTS.md or ROLES.md need neither.
2. Branch from staging, or from the lane for that area (see ROLES.md):
   `git fetch upstream` then `git switch -c my-change upstream/staging`.
   For a spec, copy it into `docs/specs/<topic>.md` first (see that
   folder's README).
3. Build it with your agent. Read every line it writes.
4. Check it: `cargo fmt`, then
   `cargo clippy --workspace --all-targets -- -D warnings`. CI runs the
   same on every desktop target, and on wasm32 for the app itself
   (`--lib --bins`). Then run `cargo test --workspace`, which CI does
   not. Run the app and try the change. For a spec, run its synthetic
   case and put the numbers you got in the PR.
5. Commit. A sign-off (`git commit -s`) is welcome: it says you wrote
   the change or have the right to submit it under the project's MIT
   licence ([Developer Certificate of Origin](https://developercertificate.org)).
6. Push to your fork and open a PR into the branch you started from,
   staging or the lane, with `Closes #<issue>` for the spec or the bug.
   Never into main: a merge there can cut a release.

One spec or bug per PR.

The rule files change only in their own small PR, approved by a
maintainer: AGENTS.md, CLAUDE.md, ROLES.md, this guide,
`docs/specs/README.md`, and the issue forms and PR template in `.github/`.

### Where code comes from

Your own, or crates under MIT, Apache-2.0 or a compatible licence, with
the origin noted in the commit message. Never anything taken from
commercial mining packages or their documentation. A good crate:

- MIT or Apache-2.0
- builds for wasm32
- pure Rust
- maintained in the last year
- few dependencies
- if it's a port, tested against the original

### What to tell your agent

- "Read AGENTS.md and docs/specs/<topic>.md. Build only what the spec
  says."
- "Find the closest existing code and reuse it. Tell me what you found
  before writing anything new."
- "Run cargo fmt and cargo clippy --workspace --all-targets and fix
  every warning."
- "Keep comments short. Don't edit AGENTS.md or the other rule files."
- "Write the PR description from the template: spec, what changed, how
  it was checked, platforms."

Your name is on the commit, so you answer for it, not the agent.
