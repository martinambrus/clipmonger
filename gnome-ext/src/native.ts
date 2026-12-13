import GLib from 'gi://GLib?version=2.0';

/** Clipboard payloads can be large enough for a JavaScript hash to freeze Shell. */
export function nativeSha256(bytes: Uint8Array): string {
  const hash = GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, GLib.Bytes.new(bytes));
  if (hash === null) throw new Error('native SHA-256 unavailable');
  return hash;
}
