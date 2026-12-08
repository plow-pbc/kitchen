#!/bin/sh
# exe.dev starts this as root at every boot; it runs the rest as the kitchen user.
# Inputs, from `ssh exe.dev new --env ...`: LINQ_TOKEN (the Linq line's API token) and OWNER_PHONE (E.164).
set -eu
if [ "$(id -u)" = 0 ]; then exec runuser -u kitchen -- "$0" "$@"; fi
: "${LINQ_TOKEN:?missing: ssh exe.dev new ... --env LINQ_TOKEN=...}" "${OWNER_PHONE:?missing: --env OWNER_PHONE=+...}"
cd "$HOME"

# The Linq CLI's login is the line switchboard and the login watcher use; a shared line takes texts only from contacts.
[ -f .linq/config.json ] || linq login --token "$LINQ_TOKEN" >/dev/null
linq contacts add "$OWNER_PHONE" >/dev/null 2>&1 || true
mkdir -p work && cd work
[ -f switchboard.toml ] || switchboard install claude

# Texts the owner a Claude login link now (once they have texted the line) and whenever Claude is logged out.
python3 /opt/kitchen-exe/login-watch.py >>"$HOME/login-watch.log" 2>&1 &

# Once Claude is logged in: join the sous to the owner's chat and open the kitchen.
until claude auth status 2>/dev/null | grep -q '"loggedIn": true'; do sleep 5; done
grep -q '^joined' switchboard.toml || printf 'joined = ["%s"]\n' "$(python3 /opt/kitchen-exe/login-watch.py --chat)" >>switchboard.toml
# A reboot resumes the saved sous and cooks; only the first boot starts a new kitchen.
if [ -d "$HOME/.kitchen/kitchens" ]; then kitchen open --resume --detach; else kitchen open --detach; fi
wait
