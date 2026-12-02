import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:http";
import test from "node:test";

test(
  "bundled RIC streams incrementally, reports failure and handles the next invoke",
  { timeout: 15000 },
  async (t) => {
    const prefix = Buffer.concat([
      Buffer.from('{"statusCode":200}'),
      Buffer.alloc(8),
      Buffer.from("first"),
    ]);
    const base = "/2018-06-01/runtime/invocation/";
    const finished = Promise.withResolvers();
    let calls = 0;
    const server = createServer((req, res) => {
      if (req.method === "GET") {
        assert.equal(req.url, base + "next");
        if (calls === 2) return;
        const fail = ++calls === 1;
        res.setHeader("Content-Type", "application/json");
        res.setHeader("Lambda-Runtime-Aws-Request-Id", String(calls));
        res.setHeader("Lambda-Runtime-Deadline-Ms", Date.now() + 15000);
        res.end(JSON.stringify({ fail }));
        return;
      }
      const fail = calls === 1;
      assert.equal(req.url, base + calls + "/response");
      assert.equal(req.headers["transfer-encoding"], "chunked");
      assert.equal(
        req.headers["lambda-runtime-function-response-mode"],
        "streaming",
      );
      assert.equal(
        req.headers["content-type"],
        "application/vnd.awslambda.http-integration-response",
      );
      const chunks = [];
      let bytes = 0;
      req.on("data", (part) => {
        chunks.push(part);
        bytes += part.length;
        if (bytes === prefix.length) {
          assert.deepEqual(Buffer.concat(chunks), prefix);
          child.send("received");
        }
      });
      req.on("end", () => {
        res.writeHead(202).end();
        if (fail) {
          assert.equal(bytes, prefix.length);
          assert.equal(
            req.trailers["lambda-runtime-function-error-type"],
            "Error",
          );
          const cause = JSON.parse(
            Buffer.from(
              req.trailers["lambda-runtime-function-error-body"],
              "base64",
            ),
          );
          assert.equal(cause.errorMessage, "failed after first chunk");
        } else {
          assert.deepEqual(req.trailers, {});
          const data = Buffer.concat(chunks);
          assert.deepEqual(
            data.subarray(prefix.length, -4),
            Buffer.alloc(8 * 1024 * 1024, 0x7f),
          );
          assert.equal(data.subarray(-4).toString(), "last");
          finished.resolve();
        }
      });
    });
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const child = fork(
      process.env.RIC_ENTRY ?? new URL("../../index.mjs", import.meta.url),
      [],
      {
        execArgv: [],
        env: {
          ...process.env,
          AWS_LAMBDA_RUNTIME_API: "127.0.0.1:" + server.address().port,
          AWS_LAMBDA_NODEJS_USE_ALTERNATIVE_CLIENT_1: "false",
          AWS_LAMBDA_FUNCTION_NAME: "test",
          AWS_LAMBDA_FUNCTION_VERSION: "$LATEST",
          AWS_LAMBDA_FUNCTION_MEMORY_SIZE: "128",
          AWS_LAMBDA_LOG_GROUP_NAME: "group",
          AWS_LAMBDA_LOG_STREAM_NAME: "stream",
          _HANDLER: "stream-handler.handler",
          LAMBDA_TASK_ROOT: import.meta.dirname,
        },
      },
    );
    t.after(() => {
      child.kill("SIGKILL");
      server.closeAllConnections();
      server.close();
    });
    child.once("exit", (code) =>
      finished.reject(new Error("runtime exited: " + code)),
    );
    await finished.promise;
  },
);
