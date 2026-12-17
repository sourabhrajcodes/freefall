"""Check ChatGPT readiness without submitting a turn, reading tokens or opening account files.

Exit codes: 0 ready, 1 check failed, 2 Codex CLI not found, 3 not signed in
with ChatGPT, 4 a required model is missing.
"""

import asyncio
import subprocess
from pathlib import Path

from .providers import chatgpt

CHECK_TIMEOUT_S = 30
REQUIRED_MODELS = ("gpt-6.1-terra", "gpt-6.3-astra")


async def check(login=False):
    exe = chatgpt.find_codex()
    if not exe:
        return 2
    status = chatgpt.login_status(exe)
    if status != "chatgpt" and login:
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
                if all(name in seen for name in REQUIRED_MODELS):
                    return 0
                cursor = page.get("nextCursor") if isinstance(page, dict) else None
                if not cursor:
                    return 4
            return 4
    except (TimeoutError, chatgpt.ProviderError):
        return 1
    finally:
        await chatgpt.close_all()


if __name__ == "__main__":
    raise SystemExit(asyncio.run(check(login=False)))
