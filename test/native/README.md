# Experimental Rust Runtime API client

This Linux addon implements the three exports of `rapid-client.node` using
Node-API. It compiles with `#![no_std]`, uses `alloc` backed by libc, and has
two Cargo dependencies with their default features disabled. Node supplies the
worker pool. There is no Tokio runtime or libcurl dependency in the addon.

- `next()` queues a blocking long poll on the libuv worker pool. The worker
  records byte offsets for Lambda metadata in the receive buffer. On the JS
  thread, Node-API creates the strings and the numeric deadline.
- `done(id, json)` and `error(id, json, cause)` synchronously post and consume
  the reply. V8 encodes the JSON straight into the outgoing request buffer.
  The request ID has already passed through `encodeURIComponent`.
- Each environment caches up to four idle sessions. A session owns its socket
  and a reusable buffer. A queued poll owns its entire session until completion.
  Buffers over 8 MiB are released on return to the pool.
- The existing JS code handles response streaming, initialization errors, and
  the alternative HTTP poller. Production TypeScript is unchanged.

## Build and switch

Use Node 22 or later, a Linux linker and recent stable Rust with Cargo. Tested
with Rust 1.100.1. The crates are pinned in `src/native/rust/Cargo.lock`.
Run `RIC_NATIVE_CLIENT=rust npm ci` to skip the C++ and curl builds. For a
checkout with both clients, run the following at the repository root.

```sh
# Compile the C++ baseline with optimization in the bundled AWS library.
CMAKE_BUILD_TYPE=Release npm ci
npm run build
NATIVE_ADDON=../../src/native/build/Release/rapid-client.node npm run test:native
npm run test:stream

# Install Rust as the active addon, keeping the C++ build in src/native/build.
npm run build:rust
npm run test:native
npm run test:stream
cargo tree --manifest-path src/native/rust/Cargo.toml --locked -e features
```

Check `CMAKE_BUILD_TYPE` in `deps/aws-lambda-cpp-src/build/CMakeCache.txt`.
With an existing cache or older CMake, explicitly rebuild the baseline before
`npm run build:rust`.

```sh
cmake -S deps/aws-lambda-cpp-src -B deps/aws-lambda-cpp-src/build -DCMAKE_BUILD_TYPE=Release
cmake --build deps/aws-lambda-cpp-src/build --target install
./scripts/postinstall.sh
```

To switch back after building both, stop the runtime and copy
`src/native/build/Release/rapid-client.node` to `rapid-client.node`. With
only the Rust build installed, run `npm ci` without `RIC_NATIVE_CLIENT`.

## Measurements

Both clients must be built and Rust must be active. All servers use loopback.
Results depend on the allocator, CPU, scheduler, Node version and local server.

```sh
npm run bench:native
node test/native/memory.mjs
```

The latency test times a warm `next()` followed by `done()` with the same
ASCII JSON in both directions. It excludes JSON parsing, serialization, and
handler execution. Each trial starts a fresh process and server, warms up,
then reports latency percentiles and a mean. Six paired trials alternate
client order. Summary statistics are medians across trials. The range gives
the smallest and largest paired latency ratios.

The memory test uses 12 paired trials with a separate server process. Each
client echoes 100 small events, 32 events of 6 MiB each, then 100 small events.
It reports resident memory after explicit GC at phase boundaries and peak
resident memory from Linux `VmHWM`, in MiB. `requireMs` measures loading the
addon in a fresh Node process with the filesystem cache warm. It excludes
runtime startup and does not measure Lambda cold starts.

## Durable execution

Install the optional test dependencies outside the checkout. The live test
uses AWS's [local test runner](https://docs.aws.amazon.com/durable-execution/testing/api-reference/)
and a loopback bridge. Each invocation envelope and result passes through the
addon. The runner's checkpoint client stays in-process. No AWS account is used.

```sh
sdk=$(mktemp -d)
npm install --prefix "$sdk" --ignore-scripts @aws/durable-execution-sdk-js@3.2.0 @aws/durable-execution-sdk-js-testing@1.4.0
export NODE_PATH="$sdk/node_modules"
for addon in cpp rust rust cpp cpp rust rust cpp cpp rust rust cpp; do
  node test/native/durable.mjs "$addon"
  STEPS_PER_WAIT=4 STEP_KIB=176 node test/native/durable.mjs "$addon"
done
MEMORY_CASE=durable STEPS_PER_WAIT=4 STEP_KIB=176 node test/native/memory.mjs
```

Each process runs one warmup and five measured workflows. Each workflow
completes eight waits in simulated time. The test verifies nine invocations,
the expected result, and exactly one execution of each checkpointed step.
The two cases accumulate 1 MiB and 5.5 MiB of step results. The local runner
supplies all state inline. SDK requests for additional pages in a deployed
workflow would bypass this addon.

For each workflow, sum the nine samples before comparing medians.
`transportMs` covers the two HTTP calls and JSON parsing and serialization.
`activeMs` also includes the SDK and handler. Both exclude bridge setup and
time between invocations. Timing uses the real monotonic clock captured before
the runner installs fake timers. The separate memory test reuses nine recorded
envelopes and short replies between the two small-event phases. It includes
JSON parsing and excludes the SDK, checkpoint store and server.

## Limits and review

The transport is specific to the trusted HTTP/1.1 Runtime API. It supports
length-delimited, chunked and close-delimited replies, with limits of 128
headers, 128 KiB for the response head and 32 MiB for the entire reply. It
requires a host and numeric port, sets a one-second connect timeout per
address, leaves long polls untimed, and never retries a partially completed
exchange. The user agent and diagnostic messages differ from the C++ client.
As upstream does, failed POSTs return `null`. The prototype also logs a generic
failure on stderr.

Long polls occupy worker-pool slots and buffered POSTs block the JS thread.
The idle cap does not limit in-flight requests. Panics and unrecoverable
allocation failures abort the Node process. The C ABI, socket lifecycle,
allocation behavior, and custom HTTP framing need independent review. This
experiment has not been validated in managed Lambda or at production concurrency.
