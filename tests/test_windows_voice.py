"""Verify voice routing with fake keys and a scripted Codex connection."""

import asyncio
import base64

import pytest

from freefall.audio.stt import make_stt, voice_stays_local
from freefall.config import Config
from freefall.providers import chatgpt
from freefall.providers.base import ProviderError


@pytest.mark.parametrize("vendor", ["openai", "gemini", "deepseek", "openai-compatible"])
def test_voice_key_is_separate(monkeypatch, vendor):
    env = vendor.upper().replace("-", "_") + "_API_KEY"
    monkeypatch.setenv(env, "task-test")
    monkeypatch.setenv("FREEFALL_VOICE_" + env, "speech-test")
    cfg = Config(provider=vendor + ":task", stt=vendor + ":asr")
    assert make_stt(cfg.stt, cfg)._key == "speech-test"
    assert cfg.api_key(vendor) == "task-test"


def test_local_voice_with_chatgpt():
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="parakeet:v3")
    assert voice_stays_local(cfg)


def test_astra_receives_audio_only(monkeypatch):
    calls = []

    class Client:
        closed = False

        async def request(self, method, params, timeout=None):
            calls.append(method)
            if method == "thread/start":
                assert params["model"] == "gpt-6.3-astra"
                assert "dynamicTools" not in params
                return {"thread": {"id": "t"}}
            assert method == "turn/start"
            assert [x["type"] for x in params["input"]] == ["text", "audio"]
            assert base64.b64decode(params["input"][1]["url"].split(",")[1]).startswith(b"RIFF")
            return {"turn": {"id": "v"}}

        def subscribe(self, tid):
            q = asyncio.Queue()
            item = {"type": "agentMessage", "text": '{"transcript":"hello"}'}
            q.put_nowait({"method": "item/completed", "params": {"item": item}})
            turn = {"id": "v", "status": "completed"}
            q.put_nowait({"method": "turn/completed", "params": {"turn": turn}})
            return q

        def unsubscribe(self, tid):
            assert tid == "t"

    async def client(self):
        return Client()

    monkeypatch.setattr(chatgpt.ChatGPTProvider, "_client", client)
    monkeypatch.setattr(chatgpt, "find_codex", lambda cfg: None)
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    stt = make_stt(cfg.stt, cfg)
    assert asyncio.run(stt.transcribe(b"", 24000)) == ""
    assert asyncio.run(stt.transcribe(bytes(4800), 24000)) == "hello"
    assert calls == ["thread/start", "turn/start"]
    assert cfg.provider == "chatgpt:gpt-6.1-terra"


def test_astra_reuses_provider_and_parses_transcript(monkeypatch):
    created = []
    requests = []

    class Client:
        closed = False

        async def request(self, method, params, timeout=None):
            requests.append(method)
            if method == "thread/start":
                assert params == {}
                return {"thread": {"id": "t"}}
            assert method == "turn/start"
            return {"turn": {"id": "v"}}

        def subscribe(self, tid):
            q = asyncio.Queue()
            item = {"type": "agentMessage", "text": '{"transcript":"hello"}'}
            q.put_nowait({"method": "item/completed", "params": {"item": item}})
            q.put_nowait({"method": "turn/completed", "params": {"turn": {"id": "v", "status": "completed"}}})
            return q

        def unsubscribe(self, tid):
            assert tid == "t"

    class Provider:
        def _thread_params(self, instructions):
            return {}

        async def _client(self):
            return Client()

    def fake_create(model, config):
        created.append((model, config))
        return Provider()

    monkeypatch.setattr(chatgpt, "create", fake_create)
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    stt = make_stt(cfg.stt, cfg)
    assert asyncio.run(stt.transcribe(bytes(4800), 24000)) == "hello"
    assert asyncio.run(stt.transcribe(bytes(4800), 24000)) == "hello"
    assert created == [("gpt-6.3-astra", cfg)]
    assert requests == ["thread/start", "turn/start", "thread/start", "turn/start"]


def test_astra_invalid_json_raises_provider_error(monkeypatch):
    requests = []

    class Client:
        closed = False

        async def request(self, method, params, timeout=None):
            requests.append(method)
            if method == "thread/start":
                return {"thread": {"id": "t"}}
            assert method == "turn/start"
            return {"turn": {"id": "v"}}

        def subscribe(self, tid):
            q = asyncio.Queue()
            item = {"type": "agentMessage", "text": "not json"}
            q.put_nowait({"method": "item/completed", "params": {"item": item}})
            q.put_nowait({"method": "turn/completed", "params": {"turn": {"id": "v", "status": "completed"}}})
            return q

        def unsubscribe(self, tid):
            assert tid == "t"

    class Provider:
        def _thread_params(self, instructions):
            return {}

        async def _client(self):
            return Client()

    monkeypatch.setattr(chatgpt, "create", lambda model, config: Provider())
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    stt = make_stt(cfg.stt, cfg)
    with pytest.raises(ProviderError, match="Invalid voice input"):
        asyncio.run(stt.transcribe(bytes(4800), 24000))
    assert requests == ["thread/start", "turn/start"]


def test_astra_failed_turn_raises_provider_error(monkeypatch):
    requests = []
    unsubscribed = []

    class Client:
        closed = False

        async def request(self, method, params, timeout=None):
            requests.append(method)
            if method == "thread/start":
                return {"thread": {"id": "t"}}
            assert method == "turn/start"
            return {"turn": {"id": "v"}}

        def subscribe(self, tid):
            q = asyncio.Queue()
            q.put_nowait({"method": "turn/completed", "params": {"turn": {"id": "v", "status": "failed"}}})
            return q

        def unsubscribe(self, tid):
            unsubscribed.append(tid)

    class Provider:
        def _thread_params(self, instructions):
            return {}

        async def _client(self):
            return Client()

    monkeypatch.setattr(chatgpt, "create", lambda model, config: Provider())
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    stt = make_stt(cfg.stt, cfg)
    with pytest.raises(ProviderError, match="audio input failed"):
        asyncio.run(stt.transcribe(bytes(4800), 24000))
    # The turn already completed (failed): no extra turn/interrupt is sent.
    assert requests == ["thread/start", "turn/start"]
    assert unsubscribed == ["t"]


def test_astra_timed_out_turn_interrupt_uses_a_short_timeout(monkeypatch):
    seen = []

    class Client:
        closed = False

        async def request(self, method, params, timeout=None):
            if method == "thread/start":
                return {"thread": {"id": "t"}}
            if method == "turn/start":
                return {"turn": {"id": "v"}}
            seen.append((method, timeout))
            return {}

        def subscribe(self, tid):
            class Never:
                async def get(self):
                    await asyncio.Future()

            return Never()

        def unsubscribe(self, tid):
            pass

    class Provider:
        def _thread_params(self, instructions):
            return {}

        async def _client(self):
            return Client()

    real_timeout = asyncio.timeout
    times = []

    def short_timeout(delay):
        times.append(delay)
        return real_timeout(0.02 if delay == 45 else delay)

    monkeypatch.setattr(asyncio, "timeout", short_timeout)
    monkeypatch.setattr(chatgpt, "create", lambda model, config: Provider())
    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    stt = make_stt(cfg.stt, cfg)
    with pytest.raises(TimeoutError):
        asyncio.run(stt.transcribe(bytes(4800), 24000))
    assert seen == [("turn/interrupt", 0.8)]
    assert all(t <= 1.0 for t in times[1:])


def test_voice_only_key_is_respected_by_doctor_and_serve(monkeypatch):
    from freefall.cli import serve_notes, voice_check

    for name in ("OPENAI_API_KEY", "DEEPSEEK_API_KEY", "FREEFALL_VOICE_OPENAI_API_KEY", "FREEFALL_EXPLICIT_SPEECH"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("DEEPSEEK_API_KEY", "deepseek-test")
    monkeypatch.setenv("FREEFALL_VOICE_OPENAI_API_KEY", "speech-test")
    cfg = Config(provider="deepseek:deepseek-flash", decider="local", stt="openai:gpt-4o-mini-transcribe")
    notes = serve_notes(cfg)
    assert cfg.stt == "openai:gpt-4o-mini-transcribe"
    assert not any("deepseek:asr" in n or "has no key" in n for n in notes)
    line, fix = voice_check(cfg)
    assert "(key missing)" not in line and fix is None


def test_explicit_speech_without_key_keeps_its_vendor(monkeypatch):
    from freefall.cli import serve_notes

    for name in ("OPENAI_API_KEY", "DEEPSEEK_API_KEY", "FREEFALL_VOICE_OPENAI_API_KEY", "FREEFALL_EXPLICIT_SPEECH"):
        monkeypatch.delenv(name, raising=False)
    monkeypatch.setenv("DEEPSEEK_API_KEY", "deepseek-test")
    monkeypatch.setenv("FREEFALL_EXPLICIT_SPEECH", "1")
    cfg = Config(provider="deepseek:deepseek-flash", decider="local", stt="openai:gpt-4o-mini-transcribe")
    notes = serve_notes(cfg)
    assert cfg.stt == "openai:gpt-4o-mini-transcribe"
    assert any("keeping the explicitly configured voice" in n for n in notes)


def test_voice_check_reports_chatgpt_not_ready_when_codex_is_missing_or_signed_out(monkeypatch):
    from freefall.cli import voice_check

    cfg = Config(provider="chatgpt:gpt-6.1-terra", stt="chatgpt:gpt-6.3-astra")
    line, fix = voice_check(cfg, find=lambda cfg: None, status=lambda exe: pytest.fail("must not probe status"))
    assert "not ready" in line and fix == chatgpt.INSTALL_HINT
    line, fix = voice_check(cfg, find=lambda cfg: "/x/codex", status=lambda exe: "signed-out")
    assert "not ready" in line and "not signed in" in fix and "codex login" in fix
    line, fix = voice_check(cfg, find=lambda cfg: "/x/codex", status=lambda exe: "api-key")
    assert "not ready" in line and "API key" in fix
    line, fix = voice_check(cfg, find=lambda cfg: "/x/codex", status=lambda exe: "chatgpt")
    assert "not ready" not in line and fix is None
