#!/usr/bin/env python3
"""A deterministic inbox agent for exercising the real supervisor and hook CLI."""
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time
import threading
import uuid

home = Path(os.environ['KITCHEN_INSTANCE'])
# The fixture owns these processes even if its supervisor dies before teardown.
fixture = Path(os.environ['KITCHEN_HOME'])
def watch_fixture():
    while fixture.is_dir():
        time.sleep(0.05)
    os._exit(0)
threading.Thread(target=watch_fixture, daemon=True).start()

execution = os.environ['KITCHEN_EXECUTION']
session = sys.argv[sys.argv.index("--resume") + 1] if "--resume" in sys.argv else execution
if "--resume" in sys.argv and (home / "exit-resume").exists():
    sys.exit(1)
if session == "missing-session":
    sys.exit(1)
name = os.environ['KITCHEN_AGENT']
root = home / 'agents' / execution
if sys.argv[1:2] == ['resume']:
    # A real Codex UI takes a moment to start before it opens its thread.
    time.sleep(0.3)
(root / 'launch-args.json').write_text(json.dumps(sys.argv[1:]))
(root / 'launch-env.json').write_text(json.dumps({k:os.environ.get(k) for k in ['CLAUDE_CODE_CHILD_SESSION','CLAUDE_CODE_PARENT_SESSION_ID','CLAUDE_CODE_MAX_OUTPUT_TOKENS','PROFILE_SENTINEL']}))
if sys.argv[1:2] == ['resume']:
    # Opening the thread is what makes the mock app server report the UI's check-in.
    (fixture / f'codex-ui-{sys.argv[2]}').touch()
    while True:
        time.sleep(1)

import tempfile
import signal
socket_dir = tempfile.TemporaryDirectory(prefix='ki-', dir=os.environ.get('KITCHEN_RUNTIME_DIR', tempfile.gettempdir()))
address = Path(socket_dir.name) / 'inbox.sock'
signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
server = socket.socket(socket.AF_UNIX)
server.bind(str(address))
server.listen()
os.environ['CLAUDE_CODE_MESSAGING_SOCKET'] = str(address)
binary = str(home / 'bin/kitchen')

def hook(event, **fields):
    payload = dict(session_id=session, hook_event_name=event, **fields)
    subprocess.run([binary, 'hook', '--marker'], input=json.dumps(payload), text=True, check=True,
                   env=dict(os.environ, CLAUDE_CODE_CHILD_SESSION='1'))

transcript = root / 'saved-transcript.jsonl'
transcript.touch()
hook('SessionStart', transcript_path=str(transcript))
while True:
    connection, _ = server.accept()
    data = b''
    while b'\n' not in data:
        part = connection.recv(65536)
        if not part:
            break
        data += part
    connection.close()
    if not data:
        continue
    frame = json.loads(data.split(b'\n')[0])
    text = frame['message']['content']
    with (root / 'received.jsonl').open('a') as f:
        f.write(json.dumps(frame) + '\n')
    if text == 'CLEAR':
        hook('SessionEnd', reason='clear')
        session = str(uuid.uuid4())
        hook('SessionStart')
        continue
    prompt = str(uuid.uuid4())
    hook('UserPromptSubmit', prompt_id=prompt, prompt=text)
    if 'CHECK_PERMISSION_PROGRESS' in text:
        def wait_agent(check):
            deadline = time.monotonic() + 6
            while True:
                state = json.loads((home / 'state.json').read_text())
                agent = state['agents'][name]
                if check(agent):
                    return agent
                assert time.monotonic() < deadline
                time.sleep(0.02)
        wait_agent(lambda a: a['prompt'] == prompt)
        transcript = root / 'tool-transcript.jsonl'
        transcript.write_text(json.dumps({'type':'assistant','message':{'usage':{'input_tokens':777}}}) + '\n')
        before = (home / 'state.json').stat().st_mtime_ns
        hook('PostToolUse', prompt_id=prompt, transcript_path=str(transcript))
        unchanged = before == (home / 'state.json').stat().st_mtime_ns
        for _ in range(2):
            hook('PermissionRequest', prompt_id=prompt)
            wait_agent(lambda a: a.get('blocked') and a['blocked']['reported'])
            hook('PostToolUse', prompt_id=prompt, transcript_path=str(transcript))
            wait_agent(lambda a: a.get('blocked') is None)
        (root / 'progress-check.json').write_text(json.dumps({'unblocked_no_write':unchanged,'context':wait_agent(lambda a: True).get('context')}))
    if 'CHECK_ROUTING' in text:
        for cwd in [Path.cwd(), Path.cwd() / 'nested']:
            cwd.mkdir(exist_ok=True)
            subprocess.run([binary, 'status'], cwd=cwd, check=True, stdout=subprocess.DEVNULL)
        (root / 'routing-ok').touch()
    delay = re.search(r'sleep=([\d.]+)', text)
    if delay:
        time.sleep(float(delay.group(1)))
    if name == 'sous' and 'EXERCISE' in text:
        subprocess.run([binary, 'hire', 'worker'], check=True, stdout=subprocess.DEVNULL)
        subprocess.run([binary, 'ticket', 'worker', 'Write the test result'], check=True, stdout=subprocess.DEVNULL)
    hook('Stop', prompt_id=prompt, last_assistant_message='SILENT' if 'CHECK_SILENT' in text else 'Completed by ' + name + ': ' + text)
