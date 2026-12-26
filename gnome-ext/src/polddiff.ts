// Pure poll-diff: offers-set + per-format fingerprint diff -> CaptureDecision. No gi:// imports.
import { sha256Hex } from './checksum.js';
import { isDenylisted, exceedsFormatLimit, withinCap, DEFAULT_MAX_BYTES, DEFAULT_FORMATS, type AppIds } from './config.js';

export interface OfferInput {
  mime: string;
  bytes?: Uint8Array;
  sizeHint?: number;
  // A probe bound proves a format limit was exceeded; its exact size is unknown.
  sizeUnknown?: boolean;
  hash?: string;
}
export interface ReportedOffer { mime: string; bytes_hint: number | null; bytes?: Uint8Array; hash: string }
export type CaptureDecision =
  | { kind: 'Ignore'; reason: 'no-change' | 'denylist' | 'self-write' | 'oversize' | 'empty' }
  | { kind: 'Report'; fingerprint: string; officePictures?: boolean; offers: ReportedOffer[]; truncated: string[]; truncatedOffers: Array<{ mime: string; bytes_hint: number | null }> }
  | { kind: 'Sensitive'; reason: 'password-hint' | 'strict' };

export const PASSWORD_HINT_MIME = 'x-kde-passwordManagerHint';
const MAX_CAPTURE_OFFERS = 256;
const MAX_CAPTURE_FORMATS = 32;
const priorityMime = (mime: string) => mime.split(';')[0].trim() === 'text/plain' ? 0 : mime.startsWith('image/') ? 1 : 2;
const canonicalMime = (mime: string) => mime === 'UTF8_STRING' ? 'text/plain' : mime;
const effectiveFormatLimit = (limit: number | undefined) => limit !== undefined && limit > 0 ? limit : 0;
const validCaptureMime = (mime: string) => mime.length <= 128 && mime.includes('/') && /^[\x20-\x7e]+$/.test(mime);

export function fingerprintOffer(o: OfferInput): string {
  const size = o.bytes ? o.bytes.length : (o.sizeHint ?? '?');
  const hash = o.hash ?? (o.bytes ? sha256Hex(o.bytes) : '');
  return `${o.mime}:${size}:${hash}`;
}
export function fingerprintOffers(offers: OfferInput[]): string {
  return offers.map(fingerprintOffer).sort().join('|');
}

interface CopyObservation { owner?: number; maxBytes: number; formatLimits: Record<string, number>; stored: boolean; sizes: OfferInput[]; fingerprint: string }

export interface PollDiffOptions { denylist?: string[]; maxBytes?: number; formatLimits?: Record<string, number>; selfWriteTtlMs?: number; formats?: string[]; strict?: boolean }
export class PollDiff {
  private lastFingerprint = '';
  private selfWriteOffers: OfferInput[] = [];
  private observations = new WeakMap<object, CopyObservation>();
  /** Whether each text read holds anything to see; an unchanged copy keeps its bytes between polls. */
  private visibleText = new WeakMap<Uint8Array, boolean>();
  private lastObservation: CopyObservation | null = null;
  private selfWriteExpiry = 0;
  private selfWriteFingerprint = '';
  private reading = false;
  denylist: string[];
  maxBytes: number;
  formatLimits: Record<string, number>;
  officePictureSplit: string[] = [];
  formats: string[];
  strict: boolean;
  /** Read nothing from a copy whose formats are never listed. */
  skipUnlisted = true;
  readonly selfWriteTtlMs: number;
  constructor(opts: PollDiffOptions = {}) {
    this.denylist = opts.denylist ?? [];
    this.formatLimits = opts.formatLimits ?? {};
    this.maxBytes = opts.maxBytes ?? DEFAULT_MAX_BYTES;
    this.formats = opts.formats ?? [...DEFAULT_FORMATS];
    this.strict = opts.strict ?? false;
    this.selfWriteTtlMs = opts.selfWriteTtlMs ?? 5000;
  }
  setReading(v: boolean): void { this.reading = v; }
  get isReading(): boolean { return this.reading; }
  private textDropped(offers: OfferInput[]): boolean {
    return offers.some((offer) => ['text/plain', 'UTF8_STRING', 'STRING', 'TEXT'].includes(offer.mime.split(';')[0].trim()) &&
      exceedsFormatLimit(offer.mime, offer.bytes?.length ?? offer.sizeHint ?? 0, this.formatLimits));
  }
  /** Once text decides the outcome, more clipboard data cannot change it. */
  skipRead(mime: string, offers: OfferInput[]): boolean {
    const textDropped = this.textDropped(offers);
    if (textDropped && ['text/html', 'text/rtf', 'application/rtf'].includes(mime.split(';')[0].trim())) return true;
    return !textDropped && offers.some((offer) => offer.mime.split(';')[0].trim() === 'text/plain' &&
      !withinCap(offer.bytes?.length ?? offer.sizeHint ?? 0, this.maxBytes));
  }
  private retained(offers: OfferInput[], office: boolean): OfferInput[] {
    const textDropped = this.textDropped(offers);
    return offers.filter((offer) => !exceedsFormatLimit(offer.mime, offer.bytes?.length ?? offer.sizeHint ?? 0, this.formatLimits) &&
      !(textDropped && (['text/html', 'text/rtf', 'application/rtf'].includes(offer.mime.split(';')[0].trim()) ||
        (office && offer.mime.startsWith('image/')))));
  }
  hasOfficeText(offers: OfferInput[]): boolean {
    return offers.some((offer) => officeDocumentOffer(offer.mime)) && offers.some((offer) =>
      ['text/plain', 'UTF8_STRING', 'STRING', 'TEXT'].includes(offer.mime.split(';')[0].trim()) && offer.bytes &&
      this.showsText(offer.bytes));
  }
  private showsText(bytes: Uint8Array): boolean {
    let shows = this.visibleText.get(bytes);
    if (shows === undefined) {
      shows = /[^\s\u0000\u200B-\u200F\uFEFF]/u.test(new TextDecoder().decode(bytes));
      this.visibleText.set(bytes, shows);
    }
    return shows;
  }
  officePictures(focusedAppId: AppIds): boolean {
    return !this.strict && isDenylisted(focusedAppId, this.officePictureSplit);
  }
  officePicturePolicy(offers: OfferInput[], focusedAppId: AppIds): { include: boolean; discard: boolean } {
    const office = offers.some((offer) => officeDocumentOffer(offer.mime));
    const visibleText = this.hasOfficeText(offers);
    const textDropped = office && this.textDropped(offers);
    const include = visibleText && !textDropped && this.officePictures(focusedAppId);
    return { include, discard: office && (textDropped || (visibleText && !include)) };
  }
  /** Register a paste-assist write; polling echoes end at different content or the TTL. */
  markSelfWrite(offers: OfferInput[], nowMs: number): void {
    // Our write replaces the last captured copy even when its echo is never polled.
    this.forget();
    const wanted = this.selectedOffers(offers).filter((offer) => !officeDocumentOffer(offer.mime));
    // Keep only identities and exact sizes, never another copy of paste bytes.
    this.selfWriteOffers = wanted.map((offer) => ({ mime: offer.mime,
      sizeHint: offer.bytes?.length ?? offer.sizeHint,
      hash: offer.hash ?? (offer.bytes ? sha256Hex(offer.bytes) : undefined) }));
    this.selfWriteExpiry = nowMs + this.selfWriteTtlMs;
  }
  private sameCopyMetadata(offers: OfferInput[], previous: OfferInput[]): boolean {
    const name = (mime: string) => mime === 'text/plain;charset=utf-8' ? 'text/plain' : mime;
    return offers.length === previous.length && offers.every((offer) => {
      const old = previous.find(candidate => name(candidate.mime) === name(offer.mime));
      if (!old) return false;
      const hash = offer.hash ?? (offer.bytes ? sha256Hex(offer.bytes) : undefined);
      if (hash && old.hash) return hash === old.hash;
      const size = offer.bytes?.length ?? offer.sizeHint;
      const oldSize = old.bytes?.length ?? old.sizeHint;
      if (size === undefined) return true;
      // Two bounded probes cannot identify unseen content. A larger probe after
      // a limit raise must not duplicate a copy whose retained hashes still match.
      return offer.sizeUnknown ? old.sizeUnknown || (oldSize !== undefined && oldSize >= size) : size === oldSize;
    });
  }
  configuredWants(mime: string): boolean {
    const canonical = canonicalMime(mime);
    return this.formats.some((format) => format === canonical ||
      (format === 'text/plain' && canonical === 'text/plain;charset=utf-8') ||
      (format === 'text/plain;charset=utf-8' && canonical === 'text/plain'));
  }
  wants(mime: string): boolean {
    return this.configuredWants(mime) && (!this.strict || mime.split(';')[0].trim() === 'text/plain' || mime === 'UTF8_STRING');
  }
  /** A valid nontext name lets the daemon record its strict refusal itself. */
  strictRefusalMimes(mimes: string[]): string[] {
    const mime = mimes.find(mime => validCaptureMime(mime) && this.configuredWants(mime) &&
      mime.split(';')[0].trim() !== 'text/plain');
    return mime ? [mime] : [];
  }
  /** Select only reportable names before reading; privacy uses the full list. */
  captureMimes(mimes: string[]): string[] {
    const usable = [...new Set(mimes.slice(0, MAX_CAPTURE_OFFERS).map(canonicalMime).filter(validCaptureMime))];
    // One document marker is enough to identify Office content in the daemon.
    // Reserve its slot so many wanted formats cannot hide that distinction.
    // The daemon matches the stand-in by its object-descriptor prefix.
    const marker = usable.find(officeDocumentOffer) ?? (mimes.slice(0, MAX_CAPTURE_OFFERS).some(officeDocumentOffer)
      ? 'application/x-openoffice-objectdescriptor-xml' : undefined);
    const wanted = usable.filter((mime) => !officeDocumentOffer(mime) && this.wants(mime));
    const slots = MAX_CAPTURE_FORMATS - (marker ? 1 : 0);
    // Crowded advertisements must not hide the ordinary text or picture.
    // Stable sorting preserves owner order within the daemon's three groups.
    if (wanted.length > slots) wanted.sort((a, b) => priorityMime(a) - priorityMime(b));
    wanted.length = Math.min(wanted.length, slots);
    return marker ? [...wanted, marker] : wanted;
  }
  private selectedOffers(offers: OfferInput[]): OfferInput[] {
    const byMime = new Map<string, OfferInput>();
    for (const offer of offers.slice(0, MAX_CAPTURE_OFFERS)) {
      const mime = canonicalMime(offer.mime);
      const previous = byMime.get(mime);
      if (!previous || (offer.bytes?.length ?? offer.sizeHint ?? 0) > (previous.bytes?.length ?? previous.sizeHint ?? 0))
        byMime.set(mime, mime === offer.mime ? offer : { ...offer, mime });
    }
    return this.captureMimes([...byMime.keys()]).map((mime) => byMime.get(mime) ?? { mime, sizeHint: 0 });
  }
  preflight(mimes: string[], focusedAppId: AppIds = null): CaptureDecision | null {
    if (mimes.includes(PASSWORD_HINT_MIME)) return { kind: 'Sensitive', reason: 'password-hint' };
    if (isDenylisted(focusedAppId, this.denylist)) return { kind: 'Ignore', reason: 'denylist' };
    if (this.strict && mimes.some((mime) => this.configuredWants(mime)) && !mimes.some((mime) => this.wants(mime)))
      return { kind: 'Sensitive', reason: 'strict' };
    return null;
  }
  decide(input: { offers: OfferInput[]; focusedAppId?: AppIds; hintValue?: string | null; ownerGeneration?: number; recopy?: boolean; nowMs: number }): CaptureDecision {
    const { offers, focusedAppId = null, nowMs } = input;
    const preflight = this.preflight(offers.map((offer) => offer.mime), focusedAppId);
    if (preflight) {
      if (input.ownerGeneration === undefined) this.forget();
      return preflight;
    }
    if (offers.length === 0 || offers.some((offer) => offer.sizeHint !== undefined &&
      (!Number.isSafeInteger(offer.sizeHint) || offer.sizeHint < 0))) {
      if (input.ownerGeneration === undefined) this.forget();
      return { kind: 'Ignore', reason: 'empty' };
    }

    const selected = this.selectedOffers(offers);
    const wanted = selected.filter((offer) => !officeDocumentOffer(offer.mime));
    const officeMarkers = selected.filter((offer) => officeDocumentOffer(offer.mime));
    const picturePolicy = this.officePicturePolicy(selected, focusedAppId);
    const includePictures = picturePolicy.include;
    const retained = this.retained(wanted, officeMarkers.length > 0)
      .filter((offer) => !(picturePolicy.discard && offer.mime.startsWith('image/')));
    const truncatedOffers = retained.filter((offer) => !withinCap(offer.bytes?.length ?? offer.sizeHint ?? 0, this.maxBytes))
      .map((offer) => ({ mime: offer.mime, bytes_hint: offer.sizeUnknown ? null : offer.bytes?.length ?? offer.sizeHint ?? null }));
    const truncated = truncatedOffers.map((offer) => offer.mime);
    // This flag permits uploading pictures alongside text; only the daemon splits history.
    const officePictures = includePictures && truncated.every((mime) => mime.startsWith('image/'));
    const wholeTruncated = truncated.length > 0 && !officePictures;
    // Decide whole-capture truncation before hashing any payload. Oversized
    // observations need only bounded MIME/size metadata, including for diff.
    const contentFp = wholeTruncated
      ? wanted.map((offer) => `${offer.mime}:${offer.sizeUnknown && input.ownerGeneration !== undefined
        ? '?' : offer.bytes?.length ?? offer.sizeHint ?? '?'}:oversize`).sort().join('|')
      : fingerprintOffers(wanted.map((offer) => retained.includes(offer) && withinCap(offer.bytes?.length ?? offer.sizeHint ?? 0, this.maxBytes)
        ? offer : { mime: offer.mime, sizeHint: offer.sizeUnknown && input.ownerGeneration !== undefined ? undefined : offer.bytes?.length ?? offer.sizeHint }));
    // A bounded prefix cannot identify two different oversized copies.
    // With an owner signal, omit unknown-size bounds so changing the limit
    // does not report the same still-oversized copy again. Keep exact sizes
    // and no-signal bounds so their existing change detection still applies.
    // Unknown sizes also occur when every offer exceeds its format limit.
    // Keep owners distinct so the daemon can explain each skipped copy.
    const genuineDrop = wanted.some((offer) => !(picturePolicy.discard && offer.mime.startsWith('image/')) &&
      (offer.sizeUnknown || exceedsFormatLimit(offer.mime, offer.bytes?.length ?? offer.sizeHint ?? 0, this.formatLimits) ||
        !withinCap(offer.bytes?.length ?? offer.sizeHint ?? 0, this.maxBytes)));
    const fp = genuineDrop && input.ownerGeneration !== undefined
      ? `${contentFp}|owner:${input.ownerGeneration}` : contentFp;
    if (this.selfWriteFingerprint) {
      if (input.ownerGeneration === undefined && nowMs <= this.selfWriteExpiry && fp === this.selfWriteFingerprint)
        return { kind: 'Ignore', reason: 'no-change' };
      this.selfWriteFingerprint = '';
    }
    if (this.selfWriteOffers.length > 0) {
      const selfWrite = nowMs <= this.selfWriteExpiry && this.sameCopyMetadata(wanted, this.selfWriteOffers);
      if (selfWrite || nowMs > this.selfWriteExpiry || input.ownerGeneration === undefined) this.selfWriteOffers = [];
      if (selfWrite) {
        // Without notifications repeated polls are echoes, until other content
        // or the TTL makes the same bytes eligible as a new copy again.
        if (input.ownerGeneration === undefined) this.selfWriteFingerprint = fp;
        return { kind: 'Ignore', reason: 'self-write' };
      }
    }
    const previous = this.lastObservation;
    // Moving the cap below stored content changes the probe, not the copy.
    // Keep the stored observation through partial raises too, so restoring the
    // cap cannot resurrect a deleted clip. Without owner signals, require its
    // metadata to match and resume ordinary polling once the limit is stable.
    const changedLimit = previous && (this.maxBytes !== previous.maxBytes ||
      Object.keys({ ...previous.formatLimits, ...this.formatLimits })
        .some(family => effectiveFormatLimit(this.formatLimits[family]) !== effectiveFormatLimit(previous.formatLimits[family])));
    if (previous?.stored && genuineDrop && changedLimit &&
      ((input.ownerGeneration !== undefined && input.ownerGeneration === previous.owner &&
        wanted.map(offer => offer.mime).sort().join('|') === previous.sizes.map(offer => offer.mime).sort().join('|')) ||
       (input.ownerGeneration === undefined && this.sameCopyMetadata(wanted, previous.sizes)))) {
      previous.maxBytes = this.maxBytes;
      previous.formatLimits = { ...this.formatLimits };
      this.lastFingerprint = fp;
      return { kind: 'Ignore', reason: 'no-change' };
    }
    // Partially stored copies also carry an owner suffix. Compare both full
    // fingerprints so restoring a limit cannot report that stored copy again.
    // The user may copy identical content again, after deleting the clip for
    // one. Only a newer owner can be such a copy.
    const recopied = input.recopy && input.ownerGeneration !== undefined && input.ownerGeneration !== previous?.owner;
    if (!recopied && ((previous?.stored && fp === previous.fingerprint) || fp === this.lastFingerprint)) {
      if (previous) { previous.maxBytes = this.maxBytes; previous.formatLimits = { ...this.formatLimits }; }
      this.lastFingerprint = fp;
      return { kind: 'Ignore', reason: 'no-change' };
    }

    const reported: ReportedOffer[] = [];
    for (const offer of wanted) {
      const size = offer.bytes?.length ?? offer.sizeHint ?? 0;
      if (!retained.includes(offer)) {
        // Keep only size metadata so the daemon can report an all-dropped copy.
        // The daemon needs this lower bound to classify a format-limit skip.
        const formatLimited = exceedsFormatLimit(offer.mime, size, this.formatLimits);
        reported.push({ mime: offer.mime, bytes_hint: offer.sizeUnknown && !formatLimited ? null : offer.bytes?.length ?? offer.sizeHint ?? null, hash: '' });
        continue;
      }
      if (!withinCap(size, this.maxBytes)) continue;
      reported.push({ mime: offer.mime, bytes_hint: offer.sizeUnknown ? null : offer.bytes?.length ?? offer.sizeHint ?? null,
        bytes: wholeTruncated ? undefined : offer.bytes,
        hash: wholeTruncated ? '' : offer.hash ?? (offer.bytes ? sha256Hex(offer.bytes) : '') });
    }
    if (officeMarkers.length > 0) {
      for (const offer of officeMarkers) reported.push({ mime: offer.mime, bytes_hint: 0, hash: '' });
    }
    if (reported.length === 0 && truncated.length === 0) return { kind: 'Ignore', reason: 'empty' };
    const decision: Extract<CaptureDecision, { kind: 'Report' }> = { kind: 'Report', fingerprint: fp, offers: reported, truncated, truncatedOffers, ...(officePictures ? { officePictures: true } : {}) };
    this.observations.set(decision, { owner: input.ownerGeneration, maxBytes: this.maxBytes, formatLimits: { ...this.formatLimits },
      stored: !wholeTruncated && reported.some(offer => offer.bytes !== undefined),
      // Retained content can distinguish equal-length copies during a limit change.
      // Dropped probes still carry only size metadata, never a prefix digest.
      sizes: wanted.map(offer => ({ mime: offer.mime, sizeHint: offer.bytes?.length ?? offer.sizeHint, sizeUnknown: offer.sizeUnknown,
        hash: !wholeTruncated && retained.includes(offer) && withinCap(offer.bytes?.length ?? offer.sizeHint ?? 0, this.maxBytes)
          ? offer.hash ?? (offer.bytes ? sha256Hex(offer.bytes) : undefined) : undefined })), fingerprint: fp });
    return decision;
  }
  commitReport(decision: Extract<CaptureDecision, { kind: 'Report' }>): void {
    this.lastFingerprint = decision.fingerprint;
    this.lastObservation = this.observations.get(decision) ?? null;
  }
  /** The observed copy is gone: the same content copied again is new. */
  forget(): void { this.lastFingerprint = ''; this.lastObservation = null; this.selfWriteOffers = []; this.selfWriteFingerprint = ''; }
  reset(): void { this.forget(); this.reading = false; }
}

/** Document markers distinguish an Office selection picture from copied content. */
export function officeDocumentOffer(mime: string): boolean {
  const name = mime.replace(/^x-os\//, '');
  return ['Embed Source', 'Object Descriptor', 'Star Embed Source (XML)', 'Star Object Descriptor (XML)'].includes(name) ||
    name.startsWith('application/x-openoffice-embed-source') || name.startsWith('application/x-openoffice-objectdescriptor');
}
