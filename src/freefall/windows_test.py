"""Connection checks for the Windows app's Test buttons.

Usage:
  python -m freefall.windows_test task  <vendor:model>
  python -m freefall.windows_test voice <speech spec>

Exit codes: 0 ready, 2 missing API key / sign-in, 3 invalid spec or setup,
4 provider check failed, 5 timed out. One short, redacted line is printed to
stdout so the app can show an actionable message without exposing secrets.
"""

from __future__ import annotations

import argparse
import asyncio
import sys

from .config import load_config, split_spec
from .redact import redact_provider_text

TASK_TIMEOUT_S = 45


def _clean(text: object) -> str:
    one = " ".join(str(text or "").split())
    one = redact_provider_text(one)
    return one[:180]


def _missing_key(message: str) -> bool:
    lower = message.lower()
    return "api key" in lower or "not signed in" in lower or "sign in" in lower


async def check_task(spec: str) -> tuple[int, str]:
    vendor, _ = split_spec(spec)
    if vendor in ("chatgpt", "codex"):
        from . import windows_chatgpt

        code = await windows_chatgpt.check(login=False, require_speech=False)
        if code == 0:
            return 0, "signed in; model listed"
        return code, ""
    from .providers import ProviderError, get_provider
    from .providers.base import Message

    try:
        cfg = load_config()
    except Exception as exc:  # bad user config
        return 3, _clean(exc)
    try:
        provider = get_provider(spec, cfg)
    except Exception as exc:
        return 3, _clean(exc)
    try:
        async with asyncio.timeout(TASK_TIMEOUT_S):
            replied = False
            stream = provider.stream([Message("user", "Reply with the single word OK.")], max_tokens=16)
            try:
                async for text in stream:
                    if text.strip():
                        replied = True
            finally:
                close = getattr(stream, "aclose", None)
                if close is not None:
                    await close()
        if replied:
            return 0, "provider replied"
        return 4, "provider returned an empty reply"
    except TimeoutError:
        return 5, "provider did not answer in time"
    except ProviderError as exc:
        message = _clean(exc)
        return (2 if _missing_key(message) else 4), message
    except Exception as exc:
        message = _clean(f"{type(exc).__name__}: {exc}")
        return (2 if _missing_key(message) else 4), message
    finally:
        from .providers import chatgpt

        try:
            await chatgpt.close_all()
        except Exception:
            pass


def check_voice(spec: str) -> tuple[int, str]:
    from .audio import local_speech  # noqa: F401 - used by voice_check
    from .cli import voice_check

    try:
        cfg = load_config()
    except Exception as exc:
        return 3, _clean(exc)
    cfg.stt = spec
    try:
        line, fix = voice_check(cfg)
    except Exception as exc:
        return 3, _clean(exc)
    if fix is None:
        return 0, _clean(line)
    lowered = fix.lower()
    return (2 if ("key" in lowered or "sign" in lowered or "not signed" in lowered) else 4), _clean(fix)


def _parse_args(argv=None):
    parser = argparse.ArgumentParser(description="Test a task or voice provider for the Freefall Windows app.")
    parser.add_argument("kind", choices=("task", "voice"))
    parser.add_argument("spec")
    return parser.parse_args(argv)


def main(argv=None) -> int:
    args = _parse_args(argv)
    if args.kind == "task":
        code, message = asyncio.run(check_task(args.spec))
    else:
        code, message = check_voice(args.spec)
    if message:
        print(message, flush=True)
    return code


if __name__ == "__main__":
    sys.exit(main())
