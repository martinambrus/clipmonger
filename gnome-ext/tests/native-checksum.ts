import { createHash } from 'node:crypto';
import { useNativeSha256 } from '../src/checksum.js';

// Node supplies native hashing for modules that ordinarily run inside Shell.
useNativeSha256(bytes => createHash('sha256').update(bytes).digest('hex'));
