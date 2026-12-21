import { WritableResponseStream } from "./response-stream.js";

const METADATA_PRELUDE_CONTENT_TYPE =
  "application/vnd.awslambda.http-integration-response";
const DELIMITER_LEN = 8;

/**
 * Exposes a helper for Lambda HTTP integrations that need a JSON metadata prelude
 * followed by a fixed‐length null delimiter before streaming the rest of the body.
 */
export class HttpResponseStream {
  /**
   * Sets the integration content type and prepends the JSON metadata and
   * eight null bytes on the first write or end, even for an empty body.
   *
   * @param underlyingStream - your streaming response sink
   * @param prelude - any JSON‐serializable metadata object
   * @returns the same stream, now wired to prepend the metadata
   */
  public static from<T extends Record<string, unknown>>(
    underlyingStream: WritableResponseStream,
    prelude: T,
  ): WritableResponseStream {
    // Override the content‐type
    underlyingStream.setContentType(METADATA_PRELUDE_CONTENT_TYPE);

    // JSON‐stringify the metadata (no nulls allowed in JSON)
    const metadataPrelude = JSON.stringify(prelude);

    // Emit the metadata before the body, including when end() is the first call.
    underlyingStream._onBeforeFirstWrite = (write) => {
      // Write the JSON prelude
      write(metadataPrelude);
      // Then write 8 null bytes
      write(new Uint8Array(DELIMITER_LEN));
    };

    return underlyingStream;
  }
}
