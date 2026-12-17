"""Test buttons' Python probe (`freefall.windows_test`): codes and sanitized messages."""

import asyncio

from freefall import cli, providers, windows_chatgpt, windows_test
from freefall.config import Config
from freefall.providers import chatgpt
from freefall.providers.base import ProviderError


class FakeProvider:
    def __init__(self, reply="OK", error=None):
        self.reply = reply
        self.error = error
        self.calls = []

    def stream(self, messages, *, max_tokens=800):
        self.calls.append((messages, max_tokens))

        async def gen():
            if self.error:
                raise self.error
            yield self.reply

        return gen()


def test_task_ok_streams_a_tiny_prompt(monkeypatch):
    provider = FakeProvider("OK")
    monkeypatch.setattr(windows_test, "load_config", lambda: Config())
    monkeypatch.setattr(providers, "get_provider", lambda spec, cfg: provider)
    monkeypatch.setattr(chatgpt, "close_all", _noop)
    code, message = asyncio.run(windows_test.check_task("openai-compatible:deepseek-v4.1-flash"))
    assert code == 0 and "replied" in message
    assert provider.calls and provider.calls[0][1] <= 16


def test_task_missing_key_maps_to_2_and_redacts(monkeypatch):
    provider = FakeProvider(error=ProviderError("no DeepSeek API key (set DEEPSEEK_API_KEY; sk-secret1234567890)"))
    monkeypatch.setattr(windows_test, "load_config", lambda: Config())
    monkeypatch.setattr(providers, "get_provider", lambda spec, cfg: provider)
    monkeypatch.setattr(chatgpt, "close_all", _noop)
    code, message = asyncio.run(windows_test.check_task("deepseek:deepseek-flash"))
    assert code == 2
    assert "sk-secret1234567890" not in message


def test_task_invalid_spec_maps_to_3(monkeypatch):
    monkeypatch.setattr(windows_test, "load_config", lambda: Config())

    def no_provider(spec, cfg):
        raise ValueError("unknown provider vendor 'nope'")

    monkeypatch.setattr(providers, "get_provider", no_provider)
    code, message = asyncio.run(windows_test.check_task("nope:model"))
    assert code == 3 and "unknown provider" in message


def test_task_chatgpt_uses_the_noninteractive_probe(monkeypatch):
    calls = []

    async def fake_check(**kwargs):
        calls.append(kwargs)
        return 0

    monkeypatch.setattr(windows_chatgpt, "check", fake_check)
    code, message = asyncio.run(windows_test.check_task("chatgpt:gpt-6.1-terra"))
    assert code == 0 and "signed in" in message
    assert calls == [{"login": False, "require_speech": False}]


def test_voice_ready_and_missing_key(monkeypatch):
    seen = []

    def fake_voice_check(cfg):
        seen.append(cfg.stt)
        return ("openai:gpt-4o-mini-transcribe", None)

    monkeypatch.setattr(windows_test, "load_config", lambda: Config())
    monkeypatch.setattr(cli, "voice_check", fake_voice_check)
    code, _ = windows_test.check_voice("openai:gpt-4o-mini-transcribe")
    assert code == 0 and seen == ["openai:gpt-4o-mini-transcribe"]

    monkeypatch.setattr(
        cli,
        "voice_check",
        lambda cfg: ("openai:gpt-4o-mini-transcribe", "needs OPENAI_API_KEY; set it"),
    )
    code, message = windows_test.check_voice("openai:gpt-4o-mini-transcribe")
    assert code == 2 and "OPENAI_API_KEY" in message

    monkeypatch.setattr(cli, "voice_check", lambda cfg: ("parakeet:v3", "install onnxruntime"))
    code, message = windows_test.check_voice("parakeet:v3")
    assert code == 4 and "onnxruntime" in message


def test_main_prints_one_sanitized_line(monkeypatch, capsys):
    async def fake_task(spec):
        return 4, "HTTP 401 authentication_error"

    monkeypatch.setattr(windows_test, "check_task", fake_task)
    assert windows_test.main(["task", "openai-compatible:x"]) == 4
    out = capsys.readouterr().out
    assert out.strip() == "HTTP 401 authentication_error"


async def _noop():
    return None
