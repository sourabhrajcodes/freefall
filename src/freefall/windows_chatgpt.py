"""Check ChatGPT readiness without submitting a turn or reading account files."""

import asyncio
import subprocess
from pathlib import Path

from .providers import chatgpt


async def check(login=False):
    exe = chatgpt.find_codex()
    if not exe:
        return 2
    status = chatgpt.login_status(exe)
    if status == "signed-out" and login:
        try:
            await asyncio.to_thread(
                subprocess.run,
                [exe, "login"],
                cwd=Path.home(),
                env=chatgpt.child_env(exe),
                stdin=subprocess.DEVNULL,
                timeout=180,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
        except (OSError, subprocess.SubprocessError):
            pass
        else:
            status = chatgpt.login_status(exe)
    if status != "chatgpt":
        return 3
    try:
        provider = chatgpt.ChatGPTProvider("", codex_bin=exe, workdir=str(Path.home() / ".freefall/chatgpt-workdir"))
        async with asyncio.timeout(60):
            await provider.warm()
        client = await provider._client()
        cursor = None
        for _ in range(20):
            page = await client.request("model/list", {"limit": 100, "cursor": cursor})
            if any(m.get("model") == "gpt-6.1-terra" for m in page.get("data", [])):
                break
            cursor = page.get("nextCursor")
            if not cursor:
                return 4
        else:
            return 4
    finally:
        await chatgpt.close_all()
    return 0


if __name__ == "__main__":
    raise SystemExit(asyncio.run(check(login=True)))
