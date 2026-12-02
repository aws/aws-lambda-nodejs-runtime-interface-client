// Measure only the client process. The parent hosts the mock Runtime API.
import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";

const small = 128;
const large = 6 * 1024 * 1024;
const replay = process.env.MEMORY_CASE === "durable";
const warm = Array(100).fill(small);
function schedule(middle) {
  return [...warm, ...middle, ...warm];
}

// Capture a real local workflow outside the measured process. The client
// receives only expected sizes and short replies over IPC.
async function record() {
  const cases = [];
  const runner = fork(new URL("durable.mjs", import.meta.url), ["rust"], {
    env: { ...process.env, RUNS: 0 },
    timeout: 30000,
  });
  runner.on("message", (fixture) => cases.push(fixture));
  const [code] = await once(runner, "exit");
  assert.equal(code, 0);
  assert.equal(cases.length, 9);
  return cases;
}

async function client(name) {
  function resident() {
    global.gc();
    return process.memoryUsage.rss() / 2 ** 20;
  }
  const require = createRequire(import.meta.url);
  const path =
    name === "cpp"
      ? "../../src/native/build/Release/rapid-client.node"
      : "../../rapid-client.node";
  const cases = replay ? (await once(process, "message"))[0] : [];
  const sizes = schedule(
    replay ? cases.map((f) => f.size) : Array(32).fill(large),
  );
  const stats = { name, baseline: resident() };
  const t = performance.now();
  const native = require(path);
  stats.requireMs = performance.now() - t;
  stats.loaded = resident();
  async function invoke(size, fixture) {
    const { bodyJson, headers } = await native.next();
    assert.equal(bodyJson.length, size);
    if (fixture) assert(JSON.parse(bodyJson).InitialExecutionState);
    native.done(
      headers["lambda-runtime-aws-request-id"],
      fixture?.output ?? bodyJson,
    );
  }
  for (const [i, size] of sizes.entries()) {
    await invoke(size, cases[i - warm.length]);
    if (i === 99) stats.small = resident();
    if (i === sizes.length - warm.length - 1) stats.large = resident();
  }
  stats.retained = resident();
  // VmHWM is reset on exec. getrusage can include the parent's pre-exec RSS.
  stats.peak =
    Number(
      /VmHWM:\s*(\d+)/.exec(readFileSync("/proc/self/status", "utf8"))[1],
    ) / 1024;
  console.log(JSON.stringify(stats));
}

async function measure() {
  let polls = 0,
    posts = 0;
  const payloads = new Map(
    [small, large].map((size) => [
      size,
      Buffer.from(JSON.stringify("a".repeat(size - 2))),
    ]),
  );
  const cases = replay ? await record() : [];
  const plan = cases.map(({ input, output }) => {
    const size = Buffer.byteLength(input);
    payloads.set(size, Buffer.from(input));
    return { size, output };
  });
  const sizes = schedule(
    replay ? plan.map((f) => f.size) : Array(32).fill(large),
  );
  const responses = replay
    ? schedule(plan.map((f) => Buffer.byteLength(f.output)))
    : sizes;
  const server = createServer((req, res) => {
    if (req.method === "GET") {
      const size = sizes[polls++];
      res
        .writeHead(200, {
          "Content-Type": "application/json",
          "Content-Length": size,
          "Lambda-Runtime-Aws-Request-Id": "test",
        })
        .end(payloads.get(size));
    } else {
      assert.equal(Number(req.headers["content-length"]), responses[posts++]);
      req
        .resume()
        .on("end", () => res.writeHead(202, { "Content-Length": 0 }).end());
    }
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  try {
    const rounds = Number(process.env.ROUNDS ?? 12);
    assert(Number.isSafeInteger(rounds) && rounds > 0);
    for (let i = 0; i < rounds; i++) {
      for (const name of i % 2 ? ["rust", "cpp"] : ["cpp", "rust"]) {
        polls = posts = 0;
        const child = fork(new URL(import.meta.url), [name], {
          execArgv: ["--expose-gc"],
          timeout: 30000,
          env: {
            ...process.env,
            AWS_LAMBDA_RUNTIME_API: "127.0.0.1:" + server.address().port,
          },
        });
        if (replay) child.send(plan);
        const [code] = await once(child, "exit");
        assert.equal(code, 0);
        assert.equal(polls, sizes.length);
        assert.equal(posts, sizes.length);
      }
    }
  } finally {
    server.close();
  }
}

if (process.argv[2]) await client(process.argv[2]);
else await measure();
