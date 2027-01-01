# xhs-cli — RedNote / Xiaohongshu CLI

[![Release](https://img.shields.io/github/v/release/forthehorde2333/xhs-cli)](https://github.com/forthehorde2333/xhs-cli/releases) [![CI](https://github.com/forthehorde2333/xhs-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/forthehorde2333/xhs-cli/actions/workflows/ci.yml) · [中文 README](README.md)

> A single-file Rust CLI for RedNote (Xiaohongshu / xhs): search notes, read comments, like/favorite, upload images, publish image-text posts, edit your own notes in place, and run a rate-limited read-only MCP server.

> **Disclaimer & Risk Notice (Read First)**
> This project is a personal research tool that calls unofficial/private endpoints. Automated access violates the Xiaohongshu User Agreement and may trigger risk-control blocks (HTTP 461/471), CAPTCHAs, content shadow-banning / throttling, feature restrictions, or account suspension.
> **Personal, low-frequency use on your own account only.** Do NOT use it for bulk marketing, spam comments, off-platform traffic funnelling, multi-account farming, fake reviews, or commercial posting. All risks and consequences are borne by the user. Interface contracts and signatures may break at any time without notice.

## Features

- **Single native Windows `.exe`, zero runtime dependencies** — mns / `x-s` / `x-s-common` / RAP signing, browser TLS fingerprinting (wreq + BoringSSL), comment pagination with nested replies, and ROS object-storage upload are all built in. Unlike browser-driven scrapers (Playwright/Puppeteer driving Chrome), it needs no browser runtime, no extension, and no manual login-session extraction; every write command is gated behind an explicit `--yes` dry-run preview.
- **Read & archive**: `search` saves results to disk and caches `xsec_token` locally (`bin/xsec_index.json`, max 500 entries); `fetch` archives full threads and images; `fetch --note` reads a single note directly by URL or note ID.
- **Engagement & publishing (write)**: `comment`, `like`, `fav`, `upload`, and `post` (title <=20 chars, body <=1000 chars, topic search).
- **In-place note editing**: `edit` updates your own published note in place (title, text, topics, images, privacy) while **keeping the same note ID and URL**; `edit-status` reads back the current state.
- **Read-only MCP server**: `mcp` speaks stdio JSON-RPC 2.0 and exposes only `search_notes` and `read_note_basic`. `search_notes` caps `keyword` at **50 chars after cleaning** (`maxLength: 50` in the schema; payloads over 100 chars are rejected by the raw gate first), and `read_note_basic` only uses same-account cached tokens while preserving `xsec_source`.
- **Local diagnostics**: `doctor` checks local cookie/fingerprint readiness without touching the network by default and **never prints cookie values**.

## Security Guardrails

- **Dry-run by default (`--yes` gate)**: Write commands never hit write endpoints without `--yes`. For engagement/post commands, preview mode makes **zero network requests**.
- **Argument rules**: `--flag value` and `--flag=value` are equivalent. When a value itself starts with `--` (for example body text that is literally `--yes`), use the equals form `--text=--yes`; the `--` separator only makes following tokens positional — it cannot supply a value to a value flag. Only a real `--yes` switch opens the gate: a value containing `--yes` is never parsed as the flag; the space form `--text --yes` is rejected as a missing value with exit code `2`.
- **`edit` dry-run reads only**: Without `--yes`, `edit` fetches your own note draft and topic bindings via read-only GETs to show a before/after preview — it never requests upload permits, never uploads images, and never sends PUT.
- **Strict single-attempt writes**: Write requests are never auto-retried. If `edit --yes` encounters a network timeout, non-JSON response, or HTTP 5xx, it returns `uncertain:true` (exit code 1) and tells you to verify with `edit-status` first instead of re-sending.
- **Readback verification on `edit`**: After the PUT is accepted, a delayed read-only readback checks title / desc / privacy / image count / hash_tag. All matching gives `verified:true`; any difference gives `verified:false` with the offending fields listed in `mismatches`, exit code still `0`, and the result must **not** be resubmitted.
- **Ownership and field preservation on `edit`**: Verifies the draft belongs to your logged-in account and matches the target ID, preserves unspecified fields (including private visibility, images, and topic bindings), and never silently resets privacy to public. The original `business_binds` is passed through as-is (no dropped bindings, no topics written into it; `null`/`[]` falls back to the platform default empty binding object, while non-empty non-object values (array, scalar, bad JSON) are rejected with exit code 1); when the draft has no privacy information and neither `--private` nor `--public` was given, the edit is refused with exit code `1` instead of guessing visibility.
- **Risk circuit breaker — no CAPTCHA bypass**: HTTP 461/471 or business codes 300012/300015 immediately stop with exit code **5** (preserving `verify_type`/`verify_uuid`); `code=-100` exits **3**. The tool **never** simulates slider CAPTCHA trajectories or auto-solves challenges. `risk-verify` is an explicit, manual QR-code step run only by the user.
- **MCP server-side throttling & circuit breaker**: Only read-only tools exist in `tools/list`; write tool names are rejected before any backend call. Calls are serialized with a minimum **3-second** interval, a default budget of **100** calls (hard cap 500), and trip a circuit breaker on any risk-control response — rejecting all subsequent calls without network traffic.
- **MCP bootstrap and budget**: The first-call `user/me` login precheck is subject to the same 3-second minimum interval (it does not consume tool budget); a local `read_note_basic` failure for a bare `note_id` missing `xsec_token` consumes no budget and makes no network request.
- **Minimal `read_note_basic` footprint**: Never expands comments, never downloads images, never writes note files to disk, caps body text at 4000 characters, and resolves missing `xsec_token` locally with zero network requests on failure.

## Download & Install (Windows x64)

1. Download `xhs-cli-*-windows-x64.zip` from [GitHub Releases](https://github.com/forthehorde2333/xhs-cli/releases).
2. Download the attached `SHA256SUMS.txt` and compare the zip hash (`Get-FileHash` in PowerShell).
3. Extract `xhs-cli.exe` to a folder on your `PATH` (no Rust/Python needed).
4. Run `xhs-cli --selftest` and `xhs-cli doctor` to verify installation.

Or build from source (requires Rust, MSVC Build Tools, `cmake`, `libclang`, `nasm`):

```bash
cargo build --release   # produces target/release/xhs-cli.exe
```

## Quick Start

### 1. Login (stored under `$XHS_HOME` / `~/.xhs-search`)

```bash
xhs-cli login send <phone>             # Send SMS code
xhs-cli login verify <phone> <code>    # Verify and save cookies.json
xhs-cli login import-cookie "a1=...; web_session=..."  # Or import an existing cookie string
```

Never share or paste `cookies.json` into chat or logs.

### 2. Read

```bash
xhs-cli search "coffee brewing" 20
xhs-cli search "coffee" --sort liked --type image --time week --format csv --out out_dir --json
xhs-cli fetch --note "<note_url_with_xsec_token>" --comments --images
xhs-cli fetch --note 1 --all-comments --images          # ordinal 1 from the last successful search
xhs-cli fetch <archive_dir> --picks 1,3                  # 1st page of comments by default; add --images to download images
xhs-cli fetch --dir <archive_dir> --picks 1,3 --replies --max-roots 5
xhs-cli suggests "coffee" --json                        # search suggestions (top 10)
xhs-cli topics "coffee" --json                          # topic candidates (up to 20)
xhs-cli doctor --json
```

### 3. Write (preview first, then `--yes`)

```bash
xhs-cli like <note_id>                 # dry-run JSON preview, exit 0, no network
xhs-cli like <note_id> --yes           # actually send once
xhs-cli post --title "Title" --text "Body" --img photo.jpg            # preview
xhs-cli post --title "Title" --text "Body" --img photo.jpg --yes     # publish

# In-place edit your own note (keep note_id):
xhs-cli edit "<note_url_or_id>" --title "New Title" --topic coffee
xhs-cli edit "<note_url_or_id>" --title "New Title" --topic coffee --yes --json
xhs-cli edit-status "<note_url_or_id>" --json
```

Notes:

- **Image formats**: PNG / JPEG / GIF / WebP (WebP covers VP8 / VP8L / VP8X). If a local image's dimensions cannot be parsed, both the `post` and `edit` dry-run previews report `null` with a warning (`edit` lists it in the `warnings` array).
- **`post` topics**: `--topic` is queried against the platform only with `--yes`; resolved topics go into `common.hash_tag` and append `#topic[topic]#` to the body (not duplicated if already present). Unresolved topics are listed in `warnings` and no fake tag is appended; any topic lookup failure (including 3/5) aborts the post with the corresponding exit code; only a miss is listed in `warnings`. When no location is given, `post_loc` is omitted (an empty `post_loc` triggers a platform parameter error).
- **`edit` topics**: A resolved `--topic` appends `#topic[topic]#` to the body and adds `{id,name,type:"topic"}` to `common.hash_tag`; an unresolved topic is written only as plain `#topic#` text and listed in `warnings`; a topic lookup failure aborts with the corresponding exit code for 3/5, while other errors degrade and are listed in `warnings`. The original `common.business_binds` is passed through unchanged as an object JSON string (`null`/`[]` falls back to the default empty binding object; non-empty non-object values are rejected with exit code 1); topics are never written into `business_binds`.
- **Number parsing**: Like / collect / comment counts accept Chinese and Latin units (`万`/`w`/`W` ×10000, `千`/`k`/`K` ×1000), thousands commas, decimals, and a trailing `+`; results are rounded and saturated to `i64::MAX`. `1.2万` now parses to `12000` (older builds truncated it to `12`), `3.5w` → `35000`, `2,345` → `2345`; empty, invalid, or negative input returns `0`.

### Exit Codes

| Code | Meaning |
|---|---|
| 0 | Success (including dry-run previews) |
| 1 | Business / network failure (or uncertain edit result — check with `edit-status`) |
| 2 | Invalid local arguments (caught before network) |
| 3 | Login expired / not logged in (`code=-100`) |
| 4 | Zero search results, or `risk-verify` timeout/cancelled |
| 5 | Risk control triggered (HTTP 461/471/429/406, or code 300011/300012/300013/300015) — stop immediately |

- **Multiple keywords & `--count`**: `--count` (or the 2nd positional) is a **per-keyword target** — `search "coffee" --keyword "tea" 20` fetches up to 20 notes for each keyword independently (it is no longer a shared budget across keywords). Results are de-duplicated across keywords by note `id` on first occurrence, while all keywords together still share the hard cap of **30** search POSTs per command. When the budget runs out (or an earlier keyword aborts) and some keyword never issued a single request, the exit code can still be 0 when earlier keywords produced rows; `warnings` names the skipped keywords and `--json` adds `requested_keywords` (all cleaned inputs) and `skipped_keywords` (never executed); the legacy `keywords` key and the `last_search.json` snapshot `query` list **only** keywords that actually issued at least one search POST.
- **Short ordinals (1..=50)**: A successful search (exit code 0) snapshots up to 50 items into `$XHS_HOME/bin/last_search.json`, bound to the current account tag. Write commands (`like 1`, `comment 1 --text ...`, `edit 1`) and `fetch --note 1` accept these ordinals locally (numbers 51..=99 are treated as plain note_ids). Invalid ordinals exit 2 for write commands or 1 for `fetch` with zero network; any non-zero search clears snapshot ordinals so stale ordinals cannot be used by mistake.
- **Comments & persistence order**: Once a note body is fetched, it is written to `note.json` (5 keys: `note`, `comments`, `note_id`, `fetched_at_ms`, `account_tag`) and Markdown immediately. If comments later hit risk control (5) or login expiry (3), the already fetched body is kept and the process exits with 5/3. `--all-comments` pages top-level comments only (default budget 20 pages / 40 requests); use `--replies` (optionally `--max-roots N`, 1..=20) to expand sub-comments. **The comment budget counts real HTTP requests**: both top-level and sub pages count whether they succeed or fail, and hitting `max_total_requests` stops all remaining roots/pages, so the total never exceeds 40 (or 200 for `--full-comments`); sub pages request `num=30` and rows are de-duplicated by non-empty comment `id` (rows without an `id` are never dropped, and sub-comments keep their chronological order). `--comment-images` and `--images` are **fully independent**: passing only `--comment-images` never fetches body images and never writes `images_manifest.json`, and the 30-image comment quota is unrelated to `--images`. In directory mode, images are downloaded **only** when `--images` is passed.
- **Unwired flags**: Later-stage flags (`--quality`, `--fields`, `--max-per-author`, `--unique-authors`, `--obsidian`, `--summary`, `--video`, `--live-photos`) are recognized and explicitly rejected with exit code 2 rather than silently ignored.

`search` / `fetch` share the same exit-code contract as write commands: risk control exits `5` and an expired login exits `3` (no longer lumped into generic `1`). On `fetch`, exit 3 or 5 stops remaining requests immediately and flushes already fetched note bodies to disk first.

## Data Directory Cache

Under `$XHS_HOME/bin/`: `cookies.json` (login state), `xsec_index.json` (token index), and `ds_cache.json` (the `_dsl` disk cache, 5-minute TTL, reusable across processes while fresh; expired entries are discarded and refetched. Within the same Session that still holds a stale `_dsl`, a failed refetch backs off for 30 seconds and reuses the in-memory stale value; with no cache at all, a failed refetch returns an error).

## MCP Setup (Claude Desktop / Cursor)

Add to your client `mcpServers` configuration (replace with your actual path to `xhs-cli.exe`):

```json
{
  "mcpServers": {
    "xhs-cli": {
      "command": "C:\\path\\to\\xhs-cli.exe",
      "args": ["mcp"]
    }
  }
}
```

Optional flag `--max-requests <N>` lowers the session request budget (default 100, hard cap 500).

## Credits

Built with reference to open-source research by [cv-cat/Spider_XHS](https://github.com/cv-cat/Spider_XHS) (MIT) and [ReaJason/xhs](https://github.com/ReaJason/xhs). Provided as-is for personal learning and research.
