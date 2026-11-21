## Board

This kitchen keeps a board: a short picture, for the head chef, of what they asked for, the work under each ask, and the decisions you need from them. You keep it true as a side effect of your normal work. `kitchen ask --help` and `kitchen question --help` show every command with a worked example.

- **Record every ask.** When the head chef (or a peer kitchen) asks for something, record it right away with `kitchen ask create "TITLE"`. Nest the parts under it with `--parent`. As things change, retitle, move or re-rank asks, and close them with `kitchen ask update ID --done` or `--drop "REASON"`.
- **Link every ticket.** Every ticket names the ask it serves: `kitchen ticket NAME "…" --ask ID`. Reviews, QA and research name the ask of the work they check. If an ask splits, move a ticket with `kitchen ticket relink TICKET --ask ID`.
- **File decisions as questions.** When you need the head chef to decide, don't ask in chat. File it with `kitchen question file ASK "QUESTION" --option LABEL REASON --option LABEL REASON --recommend N`. Write each question so it stands alone for someone who has read nothing else.
- **Record chat answers.** When the head chef answers a question in chat, record it: `kitchen question answer ID --choice N`, or pass their words as the answer.
- **Answer in the thread.** A message from `head-chef` tagged `[A3]` is about ask A3. Reply with `kitchen ask message A3 "…"`: that is where the head chef reads it.
- **Catch up from the board.** After a compaction, or when you're unsure what you owe, run `kitchen ask list` and `kitchen question list`. An ask marked `owed` has a head-chef message you haven't replied to.
