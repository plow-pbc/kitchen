#!/bin/sh
# exe.dev starts this as root at every boot; it runs the rest as the kitchen user.
set -eu
if [ "$(id -u)" = 0 ]; then exec runuser -u kitchen -- "$0" "$@"; fi
: "${PLOW_API_BASE:?missing: launch this image from Plow, which sets PLOW_API_BASE to the Plow proxy of the VM}"
mkdir -p "$HOME/work" && cd "$HOME/work"

# Cook defaults (plow's MCP server and three plugins off), which kitchen 28 and later apply at each Claude launch.
# Copied only when absent, so the owner's own file wins.
[ -e .kitchen.json ] || cp /opt/kitchen-exe/kitchen.json .kitchen.json

# plow's plugin, which brings plow's MCP server, for ~/work only: the sous here is the session that receives the
# agent's chats. The install also removes a separate plow server an older plow registered, so the sous has one.
# Cooks work in other folders, where a user-wide install would have each of them receive every chat too.
# Every boot, so Claude's cached copy of the plugin matches the plow this image installed.
plow install claude --scope local >/dev/null

# Texts the owner a Claude login link in the agent's home chat now (once it exists) and whenever Claude is logged out.
python3 /opt/kitchen-exe/login-watch.py >>"$HOME/login-watch.log" 2>&1 &

# Once Claude is logged in, open the kitchen. A reboot resumes the saved sous and cooks; only the first boot
# starts a new kitchen.
until claude auth status 2>/dev/null | grep -q '"loggedIn": true'; do sleep 5; done
if [ -d "$HOME/.kitchen/kitchens" ]; then kitchen open --resume --detach; else kitchen open --detach; fi
wait
