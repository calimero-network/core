"""`Calimero.from_env().ai()`: Private Inference in one call, over its generated
client (`client.py`)."""

import time
from typing import List, Optional

from .client import Answer, ChatRequest, InferenceClient, Message, Tool, ToolChoice

__all__ = ["AiClient"]

FIRST_WAIT = 0.25  # seconds before reading a result again
MAX_WAIT = 2.0  # the longest wait between reads
TIMEOUT = 120.0  # how long complete() waits for an answer by default


class AiClient:
    """`app` is the generated client, for every method `complete` does not cover
    (`models`, `usage`, ...)."""

    def __init__(self, app: InferenceClient):
        self.app = app

    def complete(
        self,
        model: str,
        messages: List[Message],
        *,
        max_tokens: Optional[int] = None,
        temperature: Optional[float] = None,
        tools: Optional[List[Tool]] = None,
        tool_choice: Optional[ToolChoice] = None,
        timeout: float = TIMEOUT,
    ) -> Answer:
        """The model's answer to `messages`, as in the OpenAI chat API: its message,
        why it stopped, and the tokens it used."""
        request: ChatRequest = {
            "model": model,
            "messages": messages,
            "max_tokens": max_tokens,
            "temperature": temperature,
            "tools": tools,
            "tool_choice": tool_choice,
            "stream": None,
            "callback": None,
        }
        request_id = self.app.complete(request)
        deadline = time.monotonic() + timeout
        wait = FIRST_WAIT
        while True:
            completion = self.app.result(request_id, consistency="strong")
            answer = completion["answer"]
            if answer:
                return answer
            if completion["status"] == "failed":
                raise RuntimeError(
                    f"inference request {request_id} failed: {completion['error']}"
                )
            if time.monotonic() + wait > deadline:
                raise TimeoutError(
                    f"inference request {request_id} is still pending after"
                    f" {timeout:g} s: read it later with app.result(request_id)"
                )
            time.sleep(wait)
            wait = min(wait * 2, MAX_WAIT)
