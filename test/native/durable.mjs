// Optional experiment. The SDK's local runner normally bypasses the Runtime
// API. Bridge just its invocation envelope and result over loopback.
import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { Worker, parentPort } from "node:worker_threads";

const require = createRequire(import.meta.url);
const base = "/2018-06-01/runtime/invocation/";
const id = "b847b808-0782-4c0c-a9e1-bcb3a73b5ffe";
// Capture the real clock before skipTime installs fake timers.
const now = process.hrtime.bigint;
const waits = 8;
const perWait = Number(process.env.STEPS_PER_WAIT ?? 1);
const steps = waits * perWait;
const chunk = Number(process.env.STEP_KIB ?? 128) * 1024;

function serve() {
  let payload;
  parentPort.on("message", (data) => {
    payload = Buffer.from(data);
    parentPort.postMessage("ready");
  });
  const server = createServer((req, res) => {
    if (req.method === "GET") {
      assert.equal(req.url, base + "next");
      res
        .writeHead(200, {
          "Content-Type": "application/json",
          "Content-Length": payload.length,
          "Lambda-Runtime-Aws-Request-Id": id,
          "Lambda-Runtime-Deadline-Ms": Date.now() + 900000,
        })
        .end(payload);
      return;
    }
    assert.equal(req.url, base + id + "/response");
    let result = "";
    req
      .setEncoding("utf8")
      .on("data", (s) => (result += s))
      .on("end", () => {
        res.writeHead(202, { "Content-Length": 0 }).end();
        parentPort.postMessage(result);
      });
  });
  server.listen(0, "127.0.0.1", () =>
    parentPort.postMessage(server.address().port),
  );
}

async function trial(name) {
  const {
    withDurableExecution,
    DurableExecutionInvocationInputWithClient,
  } = require("@aws/durable-execution-sdk-js");
  const {
    LocalDurableTestRunner,
  } = require("@aws/durable-execution-sdk-js-testing");
  const server = new Worker(new URL(import.meta.url));
  const [port] = await once(server, "message");
  process.env.AWS_LAMBDA_RUNTIME_API = "127.0.0.1:" + port;
  assert(["rust", "cpp"].includes(name));
  const native = require(
    name === "cpp"
      ? "../../src/native/build/Release/rapid-client.node"
      : "../../rapid-client.node",
  );
  await LocalDurableTestRunner.setupTestEnvironment({ skipTime: true });
  try {
    for (let run = -1; run < Number(process.env.RUNS ?? 5); run++) {
      let calls = 0;
      const handler = withDurableExecution(async (_, ctx) => {
        let total = 0;
        for (let i = 0; i < steps; i++) {
          const value = await ctx.step("page-" + i, async () => {
            calls++;
            return String(i % 10).repeat(chunk);
          });
          assert.equal(value.length, chunk);
          assert.equal(value[0], String(i % 10));
          total += value.length;
          if ((i + 1) % perWait === 0) await ctx.wait({ seconds: 3600 });
        }
        return total;
      });
      const samples = [];
      const runner = new LocalDurableTestRunner({
        handlerFunction: async (
          { durableExecutionClient, ...event },
          context,
        ) => {
          const input = JSON.stringify(event);
          assert(
            !event.InitialExecutionState.NextMarker,
            "expected inline state",
          );
          server.postMessage(input);
          await once(server, "message");
          const posted = once(server, "message");
          const t0 = now();
          const { bodyJson, headers } = await native.next();
          const parsed = JSON.parse(bodyJson);
          const t1 = now();
          // Restore only the test runner's out-of-band checkpoint client.
          const result = await handler(
            new DurableExecutionInvocationInputWithClient(
              parsed,
              durableExecutionClient,
            ),
            context,
          );
          const t2 = now();
          const output = JSON.stringify(result);
          native.done(headers["lambda-runtime-aws-request-id"], output);
          const t3 = now();
          const [response] = await posted;
          assert.equal(response, output);
          assert.equal(bodyJson, input);
          samples.push({
            stateBytes:
              Buffer.byteLength(input) -
              Buffer.byteLength(
                JSON.stringify({ ...event, InitialExecutionState: {} }),
              ) +
              2,
            in: Buffer.byteLength(input),
            out: Buffer.byteLength(response),
            transportMs: Number(t1 - t0 + (t3 - t2)) / 1e6,
            activeMs: Number(t3 - t0) / 1e6,
          });
          // The memory harness records one untimed workflow in a child
          // process. Only these locally generated fixtures cross IPC.
          if (process.send) process.send({ input, output });
          return JSON.parse(response);
        },
      });
      const execution = await runner.run({ payload: { test: true } });
      if (execution.getStatus() !== "SUCCEEDED")
        assert.fail(JSON.stringify(execution.getError()));
      assert.equal(execution.getResult(), steps * chunk);
      assert.equal(
        calls,
        steps,
        "completed steps must not execute again on replay",
      );
      assert.equal(samples.length, waits + 1);
      assert(samples.at(-1).in >= steps * chunk);
      if (run >= 0) console.log(JSON.stringify({ name, run, samples }));
    }
  } finally {
    await LocalDurableTestRunner.teardownTestEnvironment();
    await server.terminate();
  }
}

if (parentPort) serve();
else await trial(process.argv[2] ?? "rust");
