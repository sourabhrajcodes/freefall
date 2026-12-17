"""Check ChatGPT readiness without submitting a turn, reading tokens or opening account files.

Exit codes:
  0 ready
  1 check failed (Codex app-server did not answer)
  2 Codex CLI not found
  3 not signed in with ChatGPT (noninteractive check)
  4 a required model is missing
  5 interactive sign-in failed or did not finish
  6 interactive sign-in timed out

Automatic readiness checks are always noninteractive. Only an explicit
`--login` request (the app's Connect ChatGPT button) runs the official
`codex login` flow, in its own visible console so the person can finish it.
"""

import argparse
import asyncio
import os
import subprocess
from pathlib import Path

from .providers import chatgpt

CHECK_TIMEOUT_S = 30
LOGIN_TIMEOUT_S = 300
REQUIRED_TASK_MODEL = "gpt-6.1-terra"
REQUIRED_SPEECH_MODEL = "gpt-6.3-astra"
REQUIRED_MODELS = (REQUIRED_TASK_MODEL, REQUIRED_SPEECH_MODEL)


def _login_command(exe: str) -> list[str]:
    """Run official `codex login` in a new console and wait for it.

    The probe itself runs without a console (`CREATE_NO_WINDOW`); `cmd start`
    gives Codex its own visible window so the browser sign-in and any prompt
    can be completed by the person. Exit status is confirmed by re-reading
    `codex login status`, never by trusting this wrapper alone.
    """
    return [os.environ.get("COMSPEC", "cmd.exe"), "/c", "start", "", "/wait", exe, "login"]


def _run_login(exe: str) -> int:
    """0 when the login command finished, 5 when it failed, 6 on timeout."""
    try:
        done = subprocess.run(
            _login_command(exe),
            cwd=Path.home(),
            env=chatgpt.child_env(exe),
            timeout=LOGIN_TIMEOUT_S,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
    except subprocess.TimeoutExpired:
        return 6
    except (OSError, subprocess.SubprocessError):
        return 5
    return 0 if done.returncode == 0 else 5


async def check(login=False, require_speech=True):
    """Readiness code; runs `codex login` only when `login` is true and signed out.

    `require_speech=False` checks only the task model, so a person using local
    or other-API transcription is not blocked by a missing ChatGPT speech model.
    """
    exe = chatgpt.find_codex()
    if not exe:
        return 2
    status = chatgpt.login_status(exe)
    if status != "chatgpt" and login:
        try:
            login_code = await asyncio.to_thread(_run_login, exe)
        except Exception:
            login_code = 5
        if login_code != 0:
            return login_code
        status = chatgpt.login_status(exe)
        if status != "chatgpt":
            return 5
    if status != "chatgpt":
        return 3
    required = (REQUIRED_TASK_MODEL, REQUIRED_SPEECH_MODEL) if require_speech else (REQUIRED_TASK_MODEL,)
    try:
        provider = chatgpt.ChatGPTProvider("", codex_bin=exe, workdir=str(Path.home() / ".freefall/chatgpt-workdir"))
        async with asyncio.timeout(CHECK_TIMEOUT_S):
            await provider.warm()
            client = await provider._client()
            seen: set[str] = set()
            cursor = None
            for _ in range(20):
                page = await client.request("model/list", {"limit": 100, "cursor": cursor}, timeout=10)
                data = page.get("data") if isinstance(page, dict) else None
                for item in data if isinstance(data, list) else []:
                    if isinstance(item, dict) and isinstance(item.get("model"), str):
                        seen.add(item["model"])
                if all(name in seen for name in required):
                    return 0
                cursor = page.get("nextCursor") if isinstance(page, dict) else None
                if not cursor:
                    return 4
            return 4
    except (TimeoutError, chatgpt.ProviderError):
        return 1
    finally:
        await chatgpt.close_all()


def _parse_args(argv=None):
    parser = argparse.ArgumentParser(description="Check ChatGPT/Codex readiness for the Freefall Windows app.")
    parser.add_argument("--login", action="store_true", help="run official Codex sign-in when signed out")
    parser.add_argument("--no-speech", action="store_true", help="require only the task model, not ChatGPT speech")
    return parser.parse_args(argv)


if __name__ == "__main__":
    args = _parse_args()
    raise SystemExit(asyncio.run(check(login=args.login, require_speech=not args.no_speech)))
