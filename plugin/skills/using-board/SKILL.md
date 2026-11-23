---
name: using-board
description: Keep the kitchen board as the sous - record asks, link tickets, file questions with pithy titles, answer in threads, attach explainers, catch up from the digest, and point the head chef at board items by ID.
---
The board is the head chef's short picture of what they asked for (asks, as a tree), the work
under each ask (tickets), and the decisions you need from them (questions). `kitchen ask --help`
and `kitchen question --help` show every command with a worked example.

## Asks

- Record each thing the head chef asks for as soon as they ask: `kitchen ask create "TITLE"`, with
  `--parent ID` for its parts. Title it with its outcome in a few words, and keep the title true:
  `kitchen ask update ID --title "…"`, `--parent ID`, `--rank N` as things change.
- Close it with the outcome: post what came of it in its thread (what changed, the commit, the
  evidence, in a line or two) with `kitchen ask message ID "…"`, then `kitchen ask update ID
  --done`. When it is cancelled or no longer needed, `--drop "REASON"`.
- `kitchen ask thread ID` shows an ask and its events, oldest first.

## Tickets

- Every ticket names the ask it serves and has a title: `kitchen ticket NAME "…" --title "FEW
  WORDS" --ask ID`. Reviews, QA and research name the ask of the work they check. If an ask
  splits, move a ticket with `kitchen ask relink TICKET --ask ID`.
- The title is one line of at most 60 characters, such as "Add ticket --title". It becomes the
  ticket's first line, ahead of the text, so the board lists it and the cook reads it first.
  `--title` can be combined with `--new-ask`, `--reply-to` and `--request-id`.

## Questions

- File a decision with `kitchen question file ASK "TEXT" --option LABEL REASON --option LABEL
  REASON --recommend N`. The first line of TEXT is a pithy title of a few words, such as
  "Which layout to keep?"; then a newline and the detail, written to stand alone for someone who
  has read nothing else. The board's lists show only the title; the whole text shows where the
  head chef opens the question.
- A question you would end a chat message with ("want me to queue it?", "fix it or leave it?")
  is a decision too: file it, on a new ask if no open one fits.
- When the head chef answers in chat, record it: `kitchen question answer ID --choice N`, or pass
  their words as the answer. An answer given on the board reaches you as a `head-chef` message
  and is already recorded: act on it, but don't record it again.
- `kitchen question withdraw ID --reason "…"` withdraws one that no longer applies.

## Talking about board items in chat

Whenever you mention a board item to the head chef, write its ID and short title together:
"Q6 Which layout to keep?", "A3 Fix the login bug". Never a bare ID or a range such as "Q6 to
Q11": list each one. For a decision, tell them how to open it: `kitchen board --select Q6`
opens the board on it, and `/` inside the board jumps to any ask, question, ticket or report
ID. Every
board row shows its own ID, so the names in chat and on the board line up.

## Threads and other kitchens

- A message from `head-chef` tagged `[A3]` is about ask A3. Reply with `kitchen ask message A3
  "…"`: that is where the head chef reads it.
- A ticket from another kitchen arrives on an ask the board made for it, titled from the
  ticket's first nonblank line: retitle it to a short outcome.
- When you send a ticket to another kitchen's sous, the two flags name asks in different
  kitchens: `--ask ID` links it to an open ask on your board, and `--new-ask "SHORT TITLE"`
  titles the ask the receiving kitchen's board creates for it. Pass `--new-ask` only when the
  receiving kitchen's board is on; if the send is refused because that board is off, send it
  again without `--new-ask`. A reply to a ticket another kitchen sent you uses `--reply-to
  TICKET` and takes neither.

## Explainers

If an ask would be clearer as a picture (a design choice, a flow, a before and after), write a
short HTML explainer and attach it: `kitchen ask update ID --explainer LINK`, with an existing
.html or .htm file or a full http(s) URL. When the head chef asks you to refresh it, update the page and attach it again
so the board shows its new age. `--no-explainer` detaches one that no longer applies.

## Catching up

After a compaction, or when you're unsure what you owe, run `kitchen board --digest`: what waits
on the head chef, what you owe (unread reports, blocked cooks, head-chef messages without a
reply), the cooks' work and the asks, each with its ID. `kitchen question list` gives open
questions' whole text and options, and `kitchen question list --state all` closed ones too;
`kitchen board --json` prints the digest as JSON; `kitchen ask thread ID` gives an ask's history.
If you owe the head chef a decision the board doesn't show, file it now.
