"""A stand-in for OpenAI's API on loopback, for tests: POST /responses answers
with lines from a script, and the realtime WebSocket calls tools while the
"user" is still talking. Prints its port, then one JSON line per event.

Usage: fake_openai.py SCRIPT.json ("risk" is the safety checker's score, 0 to 4)
{"say": {"<words in the task>": ["first turn", "second turn"]},
 "heard": "<what push to talk makes of any recording>",
 "pictures": "<folder for the pictures the app sends>",
 "live": [{"after_chunks": 5, "lines": ["click @\\"Save\\""]}]}
"""

import asyncio
import base64
import json
import os
import sys

from websockets.asyncio.server import serve

SCRIPT = json.loads(open(sys.argv[1], encoding="utf-8").read())
turns: dict[str, int] = {}


def log(**event):
    print(json.dumps(event), flush=True)


def seen(body: dict) -> str:
    """The words of the last message, without its picture."""
    last = (body.get("input") or [{}])[-1]
    parts = last.get("content") if isinstance(last, dict) else last
    if isinstance(parts, str):
        return parts
    return "\n".join(p.get("text", "") for p in parts or [] if isinstance(p, dict))


def reply(body: dict) -> str:
    # The task at hand, not those before it that the messages also hold.
    text = next((line for line in seen(body).split("\n") if line.startswith("Task: ")), json.dumps(body.get("input")))
    for words, answers in SCRIPT.get("say", {}).items():
        if words in text:
            n = turns.get(words, 0)
            turns[words] = n + 1
            return answers[min(n, len(answers) - 1)]
    return SCRIPT.get("else", "")


def judge(question: dict, asked: str) -> dict:
    """The safety checker's answer: every step is harmless and has worked, and
    the task is over only when the script says so."""
    out = {"name": question["name"], "type": question["type"]}
    if question["type"] == "choice":
        return out | {"choice": question["choices"][0]["value"]}
    if question["type"] == "score":
        return out | {"score": SCRIPT.get("risk", 0)}
    no = question["name"] == "needs_replan" or "everything the task asks for" in asked
    return out | {"probability": 0.05 if no else 0.95}


def keep(body: dict) -> None:
    """Save the pictures the app sent, to look at what the model sees."""
    folder = SCRIPT.get("pictures")
    if not folder:
        return
    last = (body.get("input") or [{}])[-1]
    for p in last.get("content") or []:
        url = p.get("image_url", "") if isinstance(p, dict) else ""
        if url.startswith("data:image"):
            data = base64.b64decode(url.split(",", 1)[1])
            n = len(os.listdir(folder))
            with open(os.path.join(folder, f"model-{n:03}.jpg"), "wb") as f:
                f.write(data)


async def live(ws):
    chunks, calls = 0, 0
    waiting = list(SCRIPT.get("live", []))
    async for raw in ws:
        event = json.loads(raw)
        kind = event["type"]
        if kind == "session.update":
            log(live="open", tools=[t["name"] for t in event["session"]["tools"]])
        elif kind == "input_audio_buffer.append":
            chunks += 1
            if chunks == 1:
                await ws.send(json.dumps({"type": "input_audio_buffer.speech_started"}))
            if waiting and chunks >= waiting[0]["after_chunks"]:
                step = waiting.pop(0)
                calls += 1
                item = {
                    "type": "function_call",
                    "status": "completed",
                    "call_id": f"call_{calls}",
                    "name": step.get("tool", "act"),
                    "arguments": json.dumps(step.get("args") or {"lines": step["lines"]}),
                }
                log(live="call", chunks=chunks)
                await ws.send(json.dumps({"type": "response.output_item.done", "item": item}))
        elif kind == "conversation.item.create":
            item = event["item"]
            if item["type"] == "function_call_output":
                log(live="result", chunks=chunks, output=item["output"])
                await ws.send(json.dumps({"type": "response.done", "response": {"status": "completed"}}))


async def http(reader, writer, ws_port):
    head = await reader.readuntil(b"\r\n\r\n")
    if b"upgrade: websocket" in head.lower():
        up_reader, up_writer = await asyncio.open_connection("127.0.0.1", ws_port)
        up_writer.write(head)

        async def pump(a, b):
            try:
                while data := await a.read(65536):
                    b.write(data)
                    await b.drain()
            except OSError:
                pass
            b.close()

        await asyncio.gather(pump(reader, up_writer), pump(up_reader, writer))
        return
    size = next(int(h.split(b":")[1]) for h in head.split(b"\r\n") if h.lower().startswith(b"content-length:"))
    sent = await reader.readexactly(size)
    if b"/audio/transcriptions" in head.split(b"\r\n")[0]:
        out = json.dumps({"text": SCRIPT.get("heard", "")}).encode()
        kind = b"application/json"
    elif b"/decisions" in head.split(b"\r\n")[0]:
        questions = json.loads(sent)["questions"]
        log(judged=[q["name"] for q in questions])
        out = json.dumps({"answers": [judge(q, sent.decode()) for q in questions]}).encode()
        kind = b"application/json"
    else:
        body = json.loads(sent)
        text = reply(body)
        keep(body)
        log(asked=str(body.get("model")), said=text, **({"seen": seen(body)} if SCRIPT.get("log_seen") else {}))
        kind = b"text/event-stream"
        out = b"".join(
            b"data: " + json.dumps(event).encode() + b"\n\n"
            for event in (
                {"type": "response.output_text.delta", "delta": text},
                {"type": "response.completed", "response": {"usage": {"input_tokens": 1, "output_tokens": 1}}},
            )
        )
    writer.write(
        b"HTTP/1.1 200 OK\r\ncontent-type: " + kind + b"\r\nconnection: close\r\ncontent-length: "
        + str(len(out)).encode() + b"\r\n\r\n" + out
    )  # fmt: skip
    await writer.drain()
    writer.close()


async def main():
    async with serve(live, "127.0.0.1", 0, max_size=16 << 20) as ws:
        port = ws.sockets[0].getsockname()[1]
        server = await asyncio.start_server(lambda r, w: http(r, w, port), "127.0.0.1", 0)
        print(server.sockets[0].getsockname()[1], flush=True)
        await server.serve_forever()


asyncio.run(main())
