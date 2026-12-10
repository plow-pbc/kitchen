Code review is a `reviewer` ticket running `knightwatch` in the background, relaying verdict and findings verbatim (reviewers still review specs). Never run `knightwatch` yourself; reviewers never edit, disposition, or merge. If `knightwatch` isn't installed, tell the head chef and stop; no fallback. Run up to 3 reviews in parallel, one `reviewer` each (~10–14 Codex sessions on the shared account; watch quota pauses; rotate on high context). `--guidance` is only the test command and cleans up anything outside the review folder.

Two uses: **branch review** (local commits) and **PR review** (once pushed).

**Branch review (per chunk).** Ranges on one branch run in parallel from one checkout, no throwaway branches (`--head` ancestor of checked-out tip; `--base` any commit). After DONE, put chunk intent, expected net LOC, and rulings in `$KITCHEN_NOTES/`, pick `--head`/`--base`, and ticket: `knightwatch review branch --head <sha> --base <sha> --description <file> --guidance <how to verify>`. First pass: pre-chunk `--base`; fix round: previous reviewed head (no history—list findings to fix and all rulings).

Goal: `APPROVED` at head. You disposition findings: send every finding that blocks `APPROVED` back to the implementer to fix; decline only on the head chef's ruling (description or PR comment)—knightwatch re-raises unruled findings. Pending findings after `APPROVED` wait for closing. Escalate over-budget results (or budget-exceeding fixes) as ship-or-fix first. Three rounds max; escalate with knightwatch's case, implementer's counter, and ship-or-fix recommendation.

**PR review.** Once a PR is open, ticket `knightwatch review pr <url> --guidance <how to verify>` on its head before asking to merge, plus any watching in `$KITCHEN_WIKI/`. Different PRs run in parallel; never two on the same PR (shared fetch refs collide). Posts one PR comment (edited in place), exits 0 only on `APPROVED`, no verdict if head moves (rerun). Post PR rulings from operator's GitHub account (or give the reviewer exact text), never in `--guidance`: the CLI reads PR comments. `APPROVED` never permits merging; check `$KITCHEN_WIKI/` for what gates a merge.

### Closing a spec

Ticket `knightwatch review branch` (`--head` tip, `--base` default branch, description with spec path, rulings, pending findings). Route findings to the owning cook; once resolved, `qa` verifies end to end, then report to the head chef.
