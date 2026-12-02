// Wait for the receiver before sending the rest. A buffered response
// cannot finish this handshake.
import { once } from "node:events";

export const handler = globalThis.awslambda.streamifyResponse(
  async (event, stream) => {
    const sink = globalThis.awslambda.HttpResponseStream.from(stream, {
      statusCode: 200,
    });
    const ack = once(process, "message");
    sink.write("first");
    await ack;
    if (event.fail) throw new Error("failed after first chunk");
    let drains = 0;
    const bytes = Buffer.alloc(65536, 0x7f);
    for (let i = 0; i < 128; i++) {
      if (!sink.write(bytes)) {
        drains++;
        await once(sink, "drain");
      }
    }
    if (!drains) throw new Error("Did not exercise backpressure");
    sink.end("last");
  },
  { highWaterMark: 16384 },
);
