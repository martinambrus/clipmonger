// The Shell installs GLib hashing; tests install their native host equivalent.
// A missing provider must fail rather than hash clipboard bytes in JavaScript.
let nativeHash = null;
export function useNativeSha256(hash) { nativeHash = hash; }
export function sha256Hex(data) {
    if (!nativeHash)
        throw new Error('native SHA-256 unavailable');
    return nativeHash(typeof data === 'string' ? new TextEncoder().encode(data) : data);
}
