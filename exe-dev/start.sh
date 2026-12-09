#!/bin/sh
# exe.dev starts this as root at every boot; it runs the rest as the kitchen user.
set -eu
if [ "$(id -u)" = 0 ]; then exec runuser -u kitchen -- "$0" "$@"; fi
: "${PLOW_API_BASE:?missing: launch this image from Plow, which sets PLOW_API_BASE to the Plow proxy of the VM}"
mkdir -p "$HOME/work" && cd "$HOME/work"

# plow's MCP server and plugin for ~/work only: the sous here is the session that receives the agent's chats.
# A user-wide install would have every cook in another folder receive every chat too.
# Every boot, so Claude's cached copy of the plugin matches the plow this image installed.
plow install claude --scope local >/dev/null
# Cooks work in ~/work too. Only one session per folder receives the chats, so plow and switchboard stay the
# sous's; you-should-know's notes would wait under a cook's reply for a keypress no ticket gives. A file the
# owner wrote is kept.
[ -e .kitchen.json ] || cp /opt/kitchen-exe/kitchen.json .kitchen.json

# Texts the owner a Claude login link in the agent's home chat now (once it exists) and whenever Claude is logged out.
python3 /opt/kitchen-exe/login-watch.py >>"$HOME/login-watch.log" 2>&1 &

# Once Claude is logged in, open the kitchen. A reboot resumes the saved sous and cooks; only the first boot
# starts a new kitchen.
until claude auth status 2>/dev/null | grep -q '"loggedIn": true'; do sleep 5; done
if [ -d "$HOME/.kitchen/kitchens" ]; then kitchen open --resume --detach; else kitchen open --detach; fi
wait
