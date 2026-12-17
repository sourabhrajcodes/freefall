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
            if method == "turn/start":
                return {"turn": {"id": "v"}}
            assert method == "turn/interrupt"
            assert params == {"threadId": "t", "turnId": "v"}
            assert timeout == 3
            return {}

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
    assert requests == ["thread/start", "turn/start", "turn/interrupt"]
    assert unsubscribed == ["t"]
