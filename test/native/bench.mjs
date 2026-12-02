// An HTTP worker stands in for RAPID so synchronous POSTs cannot deadlock
// the server. Each trial runs in a fresh process with a fresh connection pool.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import { Worker, parentPort, workerData } from "node:worker_threads";

const script = fileURLToPath(import.meta.url);
const addons = {
  cpp: "../../src/native/build/Release/rapid-client.node",
  rust: "../../rapid-client.node",
};
const cases = [
  // Payload bytes in each direction, warmup calls, measured calls.
  [128, 500, 3000],
  [64 * 1024, 150, 1000],
  [1024 * 1024, 30, 200],
  [6 * 1024 * 1024, 10, 60],
];
const id = "b847b808-0782-4c0c-a9e1-bcb3a73b5ffe";
const base = "/2018-06-01/runtime/invocation/";

function serve(size) {
  const payload = Buffer.from(JSON.stringify("a".repeat(size - 2)));
  let posts = 0;
  let polls = 0;
  const server = createServer((req, res) => {
    if (req.method === "GET") {
      assert.equal(req.url, base + "next");
      polls++;
      res
        .writeHead(200, {
          "Content-Length": size,
          "Content-Type": "application/json",
          "Lambda-Runtime-Aws-Request-Id": id,
          "Lambda-Runtime-Deadline-Ms": 1900000000000,
          "Lambda-Runtime-Invoked-Function-Arn":
            "arn:aws:lambda:us-east-1:123456789012:function:test",
          "Lambda-Runtime-Trace-Id": "Root=1-00000000-abcdef;Sampled=0",
        })
        .end(payload);
      return;
    }
    assert.equal(req.url, base + id + "/response");
    assert.equal(Number(req.headers["content-length"]), size);
    req.resume().on("end", () => {
      posts++;
      res.writeHead(202, { "Content-Length": 0 }).end();
    });
  });
  server.listen(0, "127.0.0.1", () =>
    parentPort.postMessage(server.address().port),
  );
  parentPort.once("message", () => parentPort.postMessage([polls, posts]));
}

function percentile(values, p) {
  const sorted = values.toSorted((a, b) => a - b);
  const x = (sorted.length - 1) * p;
  return sorted[Math.floor(x)] * (1 - (x % 1)) + sorted[Math.ceil(x)] * (x % 1);
}

async function trial(name, [size, warm, count]) {
  const server = new Worker(script, { workerData: size });
  try {
    const [port] = await once(server, "message");
    process.env.AWS_LAMBDA_RUNTIME_API = "127.0.0.1:" + port;
    const client = createRequire(import.meta.url)(addons[name]);
    const samples = [];
    for (let i = -warm; i < count; i++) {
      const t = performance.now();
      const { bodyJson, headers } = await client.next();
      client.done(headers["lambda-runtime-aws-request-id"], bodyJson);
      const us = (performance.now() - t) * 1000;
      assert.equal(bodyJson.length, size);
      if (i >= 0) samples.push(us);
    }
    server.postMessage("counts");
    const [counts] = await once(server, "message");
    assert.deepEqual(counts, [count + warm, count + warm]);
    console.log(
      JSON.stringify({
        p50: percentile(samples, 0.5),
        p95: percentile(samples, 0.95),
        mean: samples.reduce((a, b) => a + b, 0) / count,
      }),
    );
  } finally {
    await server.terminate();
  }
}

function compare() {
  assert(
    !readFileSync(new URL(addons.cpp, import.meta.url)).equals(
      readFileSync(new URL(addons.rust, import.meta.url)),
    ),
    "Run npm run build:rust after the C++ build",
  );
  const rounds = Number(process.env.ROUNDS ?? 6);
  assert(Number.isSafeInteger(rounds) && rounds > 0);
  console.log(
    "Warm next + done, microseconds, " + process.version + " " + process.arch,
  );
  for (const [index, [size, warm, count]] of cases.entries()) {
    const pairs = [];
    for (let round = 0; round < rounds; round++) {
      const pair = {};
      for (const name of round % 2 ? ["rust", "cpp"] : ["cpp", "rust"]) {
        pair[name] = JSON.parse(
          execFileSync(process.execPath, [script, name, index], {
            encoding: "utf8",
            timeout: 60000,
          }),
        );
      }
      pairs.push(pair);
      console.log(
        JSON.stringify({ size, warm, count, round: round + 1, ...pair }),
      );
    }
    const median = (client, stat) =>
      percentile(
        pairs.map((p) => p[client][stat]),
        0.5,
      );
    for (const stat of ["p50", "p95", "mean"]) {
      const cpp = median("cpp", stat);
      const rust = median("rust", stat);
      const ratios = pairs.map((p) => p.cpp[stat] / p.rust[stat]);
      console.log(
        [
          size,
          stat,
          "cpp",
          cpp.toFixed(1),
          "rust",
          rust.toFixed(1),
          "cpp/rust",
          (cpp / rust).toFixed(2),
          "range",
          Math.min(...ratios).toFixed(2),
          Math.max(...ratios).toFixed(2),
        ].join(" "),
      );
    }
  }
}

if (parentPort) serve(workerData);
else if (process.argv[2]) await trial(process.argv[2], cases[process.argv[3]]);
else compare();
