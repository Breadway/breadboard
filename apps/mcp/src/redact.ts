// Credential redaction for anything that reaches a log.

/**
 * Scrub bearer tokens and token-shaped hex strings from text before logging.
 * Pass the exact secrets you hold when you have them; the patterns catch the
 * rest (an upstream error that echoes an Authorization header, for example).
 */
export function redactSecrets(text: string, ...secrets: Array<string | undefined>): string {
  let out = text;
  for (const secret of secrets) {
    if (secret) out = out.split(secret).join("[redacted]");
  }
  return out
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, "Bearer [redacted]")
    .replace(/\b[0-9a-f]{64}\b/gi, "[redacted]");
}
