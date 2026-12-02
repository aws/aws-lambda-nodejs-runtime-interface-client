// Run the same observable contract against either binary. The mock server
// lives on a separate event loop because done/error wait for the HTTP reply.
import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import test from "node:test";
import { Worker, parentPort } from "node:worker_threads";

const base = "/2018-06-01/runtime/invocation/";
const id = "lambda-runtime-aws-request-id";
const big = JSON.stringify("é😀".repeat(160000));
const optional = {
  "lambda-runtime-client-context": '{"client":true}',
  "lambda-runtime-cognito-identity": '{"identity":1}',
  "lambda-runtime-aws-tenant-id": "tenant",
};
const defaults = {
  "lambda-runtime-deadline-ms": 0,
  [id]: "r",
  "lambda-runtime-trace-id": "",
  "lambda-runtime-invoked-function-arn": "",
};

function serve() {
  let scenario;
  const waiting = [];
  parentPort.on("message", (name) => {
    scenario = name;
    parentPort.postMessage("ready");
  });
  const server = createServer((req, res) => {
    res.setHeader("Content-Type", "application/json");
    if (req.method === "POST") {
      let body = "";
      req
        .setEncoding("utf8")
        .on("data", (s) => (body += s))
        .on("end", () => {
          res.writeHead(scenario === "post-failed" ? 500 : 202).end("{}");
          parentPort.postMessage({ url: req.url, headers: req.headers, body });
          for (const [i, pending] of waiting.splice(0).entries())
            pending.end(String(i));
        });
      return;
    }
    assert.equal(req.url, base + "next");
    if (scenario !== "missing")
      res.setHeader("Lambda-Runtime-Aws-Request-Id", "r");
    switch (scenario) {
      case "full":
        res
          .writeHead(200, {
            ...optional,
            "Lambda-Runtime-Deadline-Ms": "1930000000012",
            "Lambda-Runtime-Invoked-Function-Arn": "arn",
            "Lambda-Runtime-Trace-Id": "trace",
            "Content-Length": Buffer.byteLength(big),
          })
          .end(big);
        break;
      case "chunked": {
        const bytes = Buffer.from(big);
        res.write(bytes.subarray(0, 4)); // split a UTF-8 code point
        res.addTrailers({ "X-End": "ok" });
        setImmediate(() => res.end(bytes.subarray(4)));
        break;
      }
      case "failed":
        res.writeHead(503).end("{}");
        break;
      case "closed":
        res.writeHead(200, { Connection: "close" }).end("{}");
        break;
      case "hold":
        waiting.push(res);
        if (waiting.length === 2) parentPort.postMessage("both pending");
        break;
      default:
        res.end("{}");
    }
  });
  server.listen(0, "127.0.0.1", () =>
    parentPort.postMessage(server.address().port),
  );
}

if (parentPort) serve();
else
  test("native Runtime API contract", { timeout: 15000 }, async (t) => {
    const server = new Worker(new URL(import.meta.url));
    t.after(() => server.terminate());
    const message = async () => (await once(server, "message"))[0];
    process.env.AWS_LAMBDA_RUNTIME_API = "127.0.0.1:" + (await message());
    const native = createRequire(import.meta.url)(
      process.env.NATIVE_ADDON ?? "../../rapid-client.node",
    );
    async function configure(name) {
      server.postMessage(name);
      assert.equal(await message(), "ready");
    }
    await t.test(
      "all Lambda metadata, numeric deadline and a large UTF-8 event",
      async () => {
        await configure("full");
        assert.deepEqual(await native.next(), {
          bodyJson: big,
          headers: {
            ...defaults,
            ...optional,
            "lambda-runtime-deadline-ms": 1930000000012,
            "lambda-runtime-invoked-function-arn": "arn",
            "lambda-runtime-trace-id": "trace",
          },
        });
      },
    );
    await t.test("chunked input and absent headers", async () => {
      await configure("chunked");
      assert.deepEqual(await native.next(), {
        bodyJson: big,
        headers: defaults,
      });
    });
    await t.test(
      "HTTP and missing-ID errors, followed by reconnect",
      async () => {
        for (const [name, code] of [
          ["failed", 503],
          ["missing", -1],
        ]) {
          await configure(name);
          await assert.rejects(native.next(), {
            message: "Failed to get next invocation, error " + code,
          });
        }
        await configure("closed");
        for (let i = 0; i < 2; i++)
          assert.equal((await native.next()).bodyJson, "{}");
      },
    );
    await t.test(
      "done and error post exact bytes and preserve encoded IDs",
      async () => {
        await configure("post");
        for (const body of ["", big, '{"emoji":"🪿"}']) {
          assert.equal(native.done("a%2Fb", body), null);
          const post = await message();
          assert.equal(post.url, base + "a%2Fb/response");
          assert.equal(post.body, body);
          assert.equal(
            Number(post.headers["content-length"]),
            Buffer.byteLength(body),
          );
          assert.equal(post.headers["content-type"], "application/json");
        }
        assert.equal(native.error("r", "{}", '{"cause":1}'), null);
        const post = await message();
        assert.equal(post.url, base + "r/error");
        assert.equal(
          post.headers["lambda-runtime-function-xray-error-cause"],
          '{"cause":1}',
        );
        await configure("post-failed");
        assert.equal(native.done("r", "{}"), null);
        await message();
      },
    );
    await t.test("synchronous argument validation", () => {
      assert.throws(() => native.done("id"), TypeError);
      assert.throws(() => native.done("id", 42), TypeError);
      assert.throws(() => native.error("id", "{}"), TypeError);
      assert.throws(() => native.error("id", "{}", null), TypeError);
    });
    await t.test(
      "two long polls do not block JS or a synchronous POST",
      async () => {
        await configure("hold");
        const results = Promise.all([native.next(), native.next()]);
        assert.equal(await message(), "both pending");
        native.done("r", "{}");
        await message();
        assert.deepEqual((await results).map((x) => x.bodyJson).sort(), [
          "0",
          "1",
        ]);
      },
    );
  });
