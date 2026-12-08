"""The server-to-client message loop.

This replaces asyncvnc's Client, which maps message type 2 to a clipboard
update and type 3 to a bell. RFC 6143 7.6 has them the other way round: 2 is
Bell and carries no payload, 3 is ServerCutText and carries a length and text.
Reading a bell as clipboard text swallows seven bytes plus a bogus length from
whatever followed, so a single bell from the remote desynchronises the stream
permanently — the next read either blocks forever or reports a nonsense
framebuffer encoding.

Type 1, SetColourMapEntries, is absent from asyncvnc's enum entirely, so a
server sending one killed the session outright.
"""

from __future__ import annotations

import asyncio
import contextlib
import struct
from dataclasses import dataclass, field
from enum import Enum

# Client-to-server message type (RFC 6143 7.5.6).
CLIENT_CUT_TEXT = 6


class ServerMessage(Enum):
    """Server-to-client message types (RFC 6143 7.6)."""

    FRAMEBUFFER_UPDATE = 0
    SET_COLOUR_MAP = 1
    BELL = 2
    CUT_TEXT = 3


@dataclass
class Session:
    """A connected session: the stream, the framebuffer, and the clipboard."""

    reader: object = field(repr=False)
    writer: object = field(repr=False)
    video: object
    clipboard: str = ""

    async def _int(self, length: int) -> int:
        return int.from_bytes(await self.reader.readexactly(length), "big")

    async def read(self) -> ServerMessage:
        """Read and act on exactly one server message."""
        return await self._handle(await self._int(1))

    async def poll(self, timeout: float) -> ServerMessage | None:
        """Read one message if it starts within `timeout`, else None.

        Only the wait for the type byte is bounded, and until that byte
        arrives nothing has been consumed, so giving up leaves the stream
        intact. Once a message has started it is read to the end.
        """
        try:
            raw = await asyncio.wait_for(self._int(1), timeout)
        except (asyncio.TimeoutError, TimeoutError):
            return None
        return await self._handle(raw)

    async def read_unless(self, wake: asyncio.Event) -> ServerMessage | None:
        """Read one message, or None if `wake` is set before one starts.

        The same guarantee as poll: only the wait for the type byte is given
        up, so nothing has been consumed and the stream stays intact. A
        message already under way always wins.
        """
        header = asyncio.ensure_future(self._int(1))
        waiter = asyncio.ensure_future(wake.wait())
        try:
            await asyncio.wait({header, waiter}, return_when=asyncio.FIRST_COMPLETED)
        finally:
            waiter.cancel()
        if not header.done():
            # readexactly takes nothing from the buffer until it has the whole
            # byte, so cancelling the wait leaves the stream as it was.
            header.cancel()
            with contextlib.suppress(asyncio.CancelledError):
                await header
            return None
        return await self._handle(header.result())

    async def _handle(self, raw: int) -> ServerMessage:
        try:
            message = ServerMessage(raw)
        except ValueError:
            raise ValueError(
                f"server sent message type {raw}, which this client does not "
                f"understand"
            ) from None

        if message is ServerMessage.FRAMEBUFFER_UPDATE:
            await self.reader.readexactly(1)  # padding
            for _ in range(await self._int(2)):
                await self.video.read()
        elif message is ServerMessage.SET_COLOUR_MAP:
            # We always ask for true colour, so the map itself is of no use,
            # but its bytes still have to be consumed.
            await self.reader.readexactly(1)  # padding
            await self._int(2)                # first colour
            count = await self._int(2)
            await self.reader.readexactly(count * 6)  # three uint16 per colour
        elif message is ServerMessage.CUT_TEXT:
            await self.reader.readexactly(3)  # padding
            length = await self._int(4)
            self.clipboard = (await self.reader.readexactly(length)).decode(
                "latin-1", "replace"
            )
        # BELL carries nothing.
        return message

    def send_cut_text(self, text: str) -> None:
        """Hand our clipboard to the server.

        Cut text is Latin-1 on the wire, so anything outside it is replaced
        rather than raising; the caller has already normalised line endings.
        """
        payload = text.encode("latin-1", "replace")
        self.writer.write(
            struct.pack(">B3xI", CLIENT_CUT_TEXT, len(payload)) + payload
        )

    async def drain(self) -> None:
        await self.writer.drain()
