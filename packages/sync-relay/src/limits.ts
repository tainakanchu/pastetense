// Kept out of index.ts: every export of the Worker's main module must be an entrypoint.
export const PROTOCOL_VERSION = 1;
/** Retention: whichever limit is hit first. */
export const RETENTION_MS = 7 * 24 * 60 * 60 * 1000;
export const MAX_ENVELOPES_PER_ROOM = 10_000;
export const MAX_BYTES_PER_ROOM = 64 * 1024 * 1024;
/** Size limits for one client message / envelope. */
export const MAX_MESSAGE_CHARS = 1_000_000;
export const MAX_ENVELOPES_PER_PUSH = 256;
export const MAX_CIPHERTEXT_CHARS = 768 * 1024;
