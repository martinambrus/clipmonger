// Oversized observations carry only metadata so the daemon can classify the
// whole copy before any ordinary payload is staged.
import { base64Encode, captureReportRequest, blobPutRequests, newClipId, CHUNK_RAW_BYTES, MAX_LINE_BYTES, type CaptureEvent, type Envelope } from './codec.js';
import type { ReportedOffer } from './polddiff.js';

export async function emitCaptureReport(
  nextId: () => string,
  request: (frame: Envelope) => Promise<unknown>,
  offers: ReportedOffer[],
  truncated: string[],
  sourceApp: string | null,
  truncatedOffers: Array<{ mime: string; bytes_hint: number | null }> = [],
  sourceApps: string[] = [],
  officePictures = false,
  initial = false,
  reportKey?: string,
  token?: string,
  sourceWindows: string[][] = [],
): Promise<unknown> {
  // Each attempt uploads again under a fresh clip ID: an earlier report may
  // have consumed its blobs, or the upload may have vanished on reconnect.
  const clip = newClipId();
  if (truncated.length > 0 && !officePictures) {
    // Keep size-only metadata for ordinary offers, including strict privacy
    // classification in the daemon. Preserve known truncated sizes; omitted
    // hints remain honestly unknown under the existing event.offers contract.
    const event: CaptureEvent = {
      clip, origin: 'Clipboard', source_app: sourceApp, sensitive: false, initial,
      ...(sourceApps.length ? { source_apps: sourceApps } : {}),
      ...(sourceWindows.length ? { source_windows: sourceWindows } : {}),
      offers: [...offers.map((offer) => ({ mime: offer.mime, bytes_hint: offer.bytes_hint })), ...truncatedOffers],
      truncated,
    };
    return request(captureReportRequest(nextId(), event, {}, reportKey, token));
  }
  const payloads: Array<{ mime: string; inline_b64: string }> = [];
  const eventOffers: CaptureEvent['offers'] = offers.map(offer => ({
    mime: offer.mime, bytes_hint: offer.bytes?.length ?? offer.bytes_hint,
    ...(offer.bytes && offer.bytes.length > CHUNK_RAW_BYTES ? { blob: true } : {}),
  }));
  const event: CaptureEvent = { clip, origin: 'Clipboard', source_app: sourceApp, sensitive: false, initial,
    ...(sourceApps.length ? { source_apps: sourceApps } : {}),
    ...(sourceWindows.length ? { source_windows: sourceWindows } : {}),
    offers: [...eventOffers, ...truncatedOffers], truncated };
  const report = captureReportRequest(nextId(), event, payloads, reportKey, token);
  routeInlinePayloads(report, offers, eventOffers);
  for (const [index, offer] of offers.entries()) {
    if (!offer.bytes) continue;
    if (eventOffers[index].blob) {
      for (const frame of blobPutRequests(nextId, clip, offer.mime, offer.bytes, offer.hash)) await request(frame);
    } else payloads.push({ mime: offer.mime, inline_b64: base64Encode(offer.bytes) });
  }
  return request(report);
}

/** Plan the combined frame before encoding payloads, so large multi-format
 * copies avoid both oversized frames and wasted base64 work on the Shell. */
function routeInlinePayloads(report: Envelope, offers: ReportedOffer[], eventOffers: CaptureEvent['offers']): void {
  const encoder = new TextEncoder();
  const candidates = offers.flatMap((offer, index) => {
    if (!offer.bytes || eventOffers[index].blob) return [];
    // Include the array entry wrapper so routing respects the actual wire size.
    const cost = encoder.encode(JSON.stringify({ mime: offer.mime, inline_b64: '' })).length + 4 * Math.ceil(offer.bytes.length / 3);
    return [{ index, cost, size: offer.bytes.length }];
  });
  let count = candidates.length;
  let size = encoder.encode(JSON.stringify(report)).length
    + candidates.reduce((sum, candidate) => sum + candidate.cost, 0) + Math.max(0, count - 1);
  for (const candidate of candidates.sort((a, b) => b.size - a.size)) {
    if (size <= MAX_LINE_BYTES) break;
    eventOffers[candidate.index].blob = true;
    size += ',"blob":true'.length - candidate.cost - (count > 1 ? 1 : 0);
    count--;
  }
}
