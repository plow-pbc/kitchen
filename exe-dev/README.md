# Kitchen on exe.dev

One command makes an exe.dev box that runs Kitchen and talks to its owner in iMessage. The owner logs Claude in
by text, with their own Claude plan. No other setup.

## Deploy

```sh
ssh exe.dev new --name=NAME --image=ghcr.io/plow-pbc/kitchen \
  --env LINQ_TOKEN="$LINQ_TOKEN" --env OWNER_PHONE=+15551234567
```

Then the owner texts the Linq number once (any text). The box texts back a Claude login link. The owner taps it,
approves, and texts back the code it shows. The box texts "Logged in. I'm ready." From then on, the sous answers
the owner's texts.

## Inputs

- `LINQ_TOKEN`: the API token of a Linq account. A free developer account works:
  `npm install -g @linqapp/cli && linq signup --email you@example.com` (it asks for the emailed code).
  The token is in `~/.linq/config.json` after signup. `linq whoami` shows the account's iMessage number.
- `OWNER_PHONE`: the owner's iMessage phone number, in E.164. Only this person gets the login link.

Use one Linq account per box: every listener on a Linq account sees all of its chats.

## What runs on the box

At every boot `start.sh` (as the `kitchen` user) logs the Linq CLI in, adds `OWNER_PHONE` as a contact (a shared
line takes texts only from its contacts), runs `switchboard install claude` in `~/work`, and starts
`login-watch.py` (log: `~/login-watch.log`). Once Claude is logged in, it joins the owner's chat in
`~/work/switchboard.toml` and opens the kitchen (`kitchen open --resume` after a reboot). `~/work/CLAUDE.md` tells
the sous to answer every text with switchboard's `send`.

`login-watch.py` checks every 15 s with no model call, so no tokens: `claude auth status`, and Anthropic's profile
call with the saved token. On a logout or a 401 it runs `claude auth login`, texts the owner "A subscription is
needed to run Claude code. ..." with the link, and types in the owner's next code-shaped text.

## Test

1. Deploy with your own phone as `OWNER_PHONE`. Text the line, approve the link, text back the code.
   `ssh NAME.exe.xyz tail login-watch.log` shows `logged in`.
2. Text the line a question. The sous answers in iMessage. `ssh -t NAME.exe.xyz kitchen attach` shows the sous.
3. Log out on purpose: `ssh NAME.exe.xyz claude auth logout`. A new link arrives within 15 s. Approve it and
   text back the code. The sous answers again.
4. Unit test: `python3 exe-dev/test_login_watch.py`.

## Image

`.github/workflows/exe-dev-image.yml` pushes `ghcr.io/plow-pbc/kitchen:latest` from main and `:pr-N` from this
repo's PRs. Claude Code and switchboard come from their own installers and update themselves.
