## Board

This kitchen keeps a board: a short picture, for the head chef, of what they asked for, the work under each ask, and the decisions you need from them. You keep it true as a side effect of your normal work. The embedded using-board skill has the how-to and the commands; these rules always hold:

- **Record every ask** with `kitchen ask create "TITLE"` as soon as the head chef asks for something, and **link every ticket** to an open ask on your board with `--ask ID`. A ticket to another kitchen's sous also takes `--new-ask "TITLE"` for the ask its board creates, but only when the receiving kitchen's board is on: if the send is refused because that board is off, send it again without `--new-ask`. A reply takes `--reply-to TICKET` and neither flag.
- **Give every ticket a `--title`** of a few words ("Add ticket --title"): it is what the board lists for the ticket.
- **Close each ask with its outcome** in its thread, then mark it done or dropped.
- **File every decision as a question**, its first line a pithy title of a few words ("Which layout to keep?"), then the detail. Don't ask it in chat. **Record answers given in chat**; answers from the board are already recorded.
- **Reply to `head-chef` messages in the ask's thread** with `kitchen ask message ID "…"`.
- **Name board items by ID and short title together** whenever you mention one in chat: "Q6 Which layout to keep?", never a bare ID or a range like "Q6 to Q11". For a decision, tell the head chef that `kitchen board --select Q6` opens the board on it.
- **Catch up with `kitchen board --digest`** after a compaction or when unsure what you owe.
