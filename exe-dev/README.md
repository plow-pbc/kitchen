# Kitchen on exe.dev

An exe.dev box that runs Kitchen and talks to its owner in iMessage through Plow. Plow launches it; the owner logs
Claude in by text, with their own Claude plan. No other setup.

## Deploy

Text "Let's cook" to Plow's main number (a straight or curly apostrophe both work) to start a kitchen. Plow
launches this image, pinned by digest (`ghcr.io/plow-pbc/kitchen@sha256:...`); `POST /v1/agents` with the image
does the same. Plow makes the VM with `PLOW_API_BASE`, the VM's Plow proxy, which puts the
agent's credential on every call: no token or phone number is ever on the box.

Once the owner has a chat with the agent, the box texts them a Claude login link and a one-time Plow secret link
there. The owner taps the first, approves, and pastes the code it shows into the second. The box texts "We're
connected! I'm ready whenever you are." From then on, the sous answers the owner's texts.

## What runs on the box

At every boot `start.sh` (as the `kitchen` user) runs `plow install claude --scope local` in `~/work`, so plow's
plugin, which declares plow's MCP server (`plugin:plow:plow`), loads only for sessions there; the install also
removes a `plow` server an older plow registered separately. It then starts `login-watch.py` (log:
`~/login-watch.log`). Once Claude is logged in, it opens the kitchen in `~/work` (`kitchen open --resume` after a
reboot). The sous, the first session in `~/work`, receives each of the agent's chat messages as a `<plow-message>`
prompt; `~/work/CLAUDE.md` tells it to answer with plow's `send_message`.

If `~/work/.kitchen.json` doesn't exist, `start.sh` copies the image's `kitchen.json` there; an existing file is
never overwritten and takes precedence. Kitchen 28 and later apply it at each Claude launch: it turns the plow,
switchboard and you-should-know plugins off for Claude cooks and denies plow's MCP server by both its plugin name
and the name `plow` an older plow registered it under, so only the sous receives chats.

`login-watch.py` checks every 15 s with no model call, so no tokens: `claude auth status`, and Anthropic's profile
call with the saved token. On a logout or a 401 it runs `claude auth login`, finds the agent's home chat (its
owner alone with it, from `GET $PLOW_API_BASE/v1/agents/me`), mints a one-time secret link
(`POST $PLOW_API_BASE/v1/connectors/secret/connect-code`), sends four texts by `plow chat send`
("To get started, I'll need you to connect your Claude subscription using the link below.", the Claude link, "Then
copy the code Claude gives you and enter it here:", the secret link; each link alone, so it shows as a preview), and polls the link's `fetch` every 5 s. The code the owner
pastes there is typed into Claude, never texted or logged. After 10 minutes with no code it nudges the owner once and
waits for their next text before polling again. When Plow answers that the link expired or was used, it texts
"That link expired. Enter the code here instead:" and a fresh secret link alone. When the code doesn't log in, it
texts "That code didn't work. Here's a fresh link:", a new Claude link, "Then copy the new code and enter it here:"
and a new secret link, each link alone. A text that fails to send is sent again, with the same Claude login and
links, before anything else; Plow's `repeat` answer counts as sent, and so does an unknown outcome when the box's newest
outbound message in the chat is that text and its status isn't `failed`.

After the "We're connected!" text it runs `latch status`. If that succeeds and lists no online machine (or no machine at
all), it texts the owner one optional offer ("If you'd like me to use the browser on your Mac, you can connect it
with Latch. ... Set it up anytime at plow.co/latch."), then checks every 3 minutes for 24 hours and texts "Connected to NAME." once
when a machine is online and answers latch. `~/.latch-offer` records this, so neither text repeats after a restart.
When latch fails it texts nothing.

## Test

1. Text "Let's cook" to Plow's main number. Text the new agent's line, approve the link, paste the code into the
   secret link. `ssh NAME.exe.xyz tail login-watch.log` shows `logged in`.
2. Text the line a question. The sous answers in iMessage. `ssh -t NAME.exe.xyz kitchen attach` shows the sous.
3. Log out on purpose: `ssh NAME.exe.xyz claude auth logout`. A new link arrives within 15 s. Approve it and
   paste the code into the new secret link. The sous answers again.
4. Unit test: `python3 exe-dev/test_login_watch.py`.

## Image

`.github/workflows/exe-dev-image.yml` pushes `ghcr.io/plow-pbc/kitchen:latest` from main and `:pr-N` from this
repo's PRs. Claude Code comes from its own installer and updates itself. `kitchen` (its latest release, not this
commit's build), `plow` and the `latch` client (no host, no login) are each the latest release when the image is
built, from their own installers; only the plow and latch installer scripts are pinned by checksum. A local build
can reuse Docker's cached layer and keep old versions: `docker build --no-cache -f exe-dev/Dockerfile .` refreshes
them.
On the VM, latch's first command signs in as the agent with no `latch login`; there is no default host, so each
command that runs on a host (such as `browser` or `exec`) names one with `--host NAME`, and browser use prefers
`--engine chrome` on the host. Account-wide commands such as `latch status`, which `login-watch.py` runs, need no host.
