#!/usr/bin/env python3
"""Keep LEARNING.md: short, essential lessons about what did not work.

Modes (first argument), each fed the hook's JSON on stdin:
  start    SessionStart: put LEARNING.md in context so lessons are used.
  failed   PostToolUseFailure (Bash): log the failed command as a candidate
           and ask for a one-line lesson if it taught something non-obvious.
  edited   PostToolUse (Write|Edit): when LEARNING.md grows past the cap,
           ask for it to be compacted.
  stop     Stop: once per session, if commands failed and LEARNING.md was not
           touched, ask to record a lesson or say none applies.

Never fails the tool call: any error exits 0 silently.
"""
import json
import os
import sys
import time

ROOT = os.environ.get("CLAUDE_PROJECT_DIR") or os.getcwd()
LEARNING = os.path.join(ROOT, "LEARNING.md")
CANDIDATES = os.path.join(ROOT, ".claude", "learning-candidates.log")
MAX_LINES = 60
MAX_BYTES = 6000
FORMAT = "- <area>: <what failed> -> <do this instead> (<why, few words>)"


def emit(event, text):
    print(json.dumps({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}}))


def size():
    try:
        with open(LEARNING, encoding="utf-8") as f:
            data = f.read()
        return data, len(data.splitlines()), len(data.encode("utf-8"))
    except OSError:
        return "", 0, 0


def session_candidates(sid):
    try:
        with open(CANDIDATES, encoding="utf-8") as f:
            rows = [json.loads(l) for l in f if l.strip()]
    except (OSError, ValueError):
        return []
    return [r for r in rows if r.get("session") == sid]


def main():
    mode = sys.argv[1] if len(sys.argv) > 1 else ""
    try:
        hook = json.load(sys.stdin)
    except ValueError:
        hook = {}
    sid = hook.get("session_id", "")

    if mode == "start":
        data, lines, _ = size()
        if data.strip():
            emit("SessionStart", "Lessons from earlier sessions (LEARNING.md). Do not repeat these:\n" + data)

    elif mode == "failed":
        cmd = (hook.get("tool_input") or {}).get("command", "")
        err = str(hook.get("error") or hook.get("tool_response") or "")[-300:]
        os.makedirs(os.path.dirname(CANDIDATES), exist_ok=True)
        with open(CANDIDATES, "a", encoding="utf-8") as f:
            f.write(json.dumps({"session": sid, "at": int(time.time()), "cmd": cmd[:300], "err": err}) + "\n")
        # keep the log small: last 200 entries
        with open(CANDIDATES, encoding="utf-8") as f:
            rows = f.readlines()[-200:]
        with open(CANDIDATES, "w", encoding="utf-8") as f:
            f.writelines(rows)
        emit("PostToolUseFailure",
             "Command failed. Once you know the cause: if it is non-obvious and likely to recur "
             "(wrong tool, flag, path, env, ordering), add ONE line to LEARNING.md as\n" + FORMAT +
             "\nSkip typos and one-offs. Replace or merge an existing line rather than adding a near-duplicate.")

    elif mode == "edited":
        path = (hook.get("tool_input") or {}).get("file_path", "")
        if os.path.basename(path) != "LEARNING.md":
            return
        _, lines, nbytes = size()
        if lines > MAX_LINES or nbytes > MAX_BYTES:
            emit("PostToolUse",
                 f"LEARNING.md is {lines} lines / {nbytes} bytes (cap {MAX_LINES} lines / {MAX_BYTES} bytes). "
                 "Compact it now: merge related lines into one rule or formula, drop lessons now enforced by "
                 "code, tests or docs, keep each line under ~160 characters.")

    elif mode == "stop":
        if hook.get("stop_hook_active"):
            return
        fails = session_candidates(sid)
        if not fails:
            return
        marker = os.path.join(ROOT, ".claude", f".learning-asked-{sid}")
        if os.path.exists(marker):
            return
        try:
            touched = os.path.getmtime(LEARNING) >= min(r["at"] for r in fails)
        except OSError:
            touched = False
        if touched:
            return
        open(marker, "w").close()
        cmds = "\n".join("  " + r["cmd"][:120] for r in fails[-5:])
        print(json.dumps({"decision": "block", "reason":
            f"{len(fails)} command(s) failed this session, LEARNING.md unchanged:\n{cmds}\n"
            "If any failure taught a reusable lesson, add one line to LEARNING.md as\n" + FORMAT +
            "\nOtherwise reply 'no lesson' and stop."}))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        pass
    sys.exit(0)
