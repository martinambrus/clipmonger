// Known source widths avoid native probes for common clipboard encodings.
// Other labels are checked by the same converter used for bounded text.
const singleByteLabels = `
ANSI_X3.4-1968 ANSI_X3.4-1986 ANSI_X3.4 ARMSCII-8 ASCII CP037 CP437 CP819 CP850 CP852 CP855 CP857
CP858 CP860 CP861 CP862 CP863 CP864 CP865 CP866 CP869 CP1250 CP1251 CP1252 CP1253 CP1254 CP1255
CP1256 CP1257 CP1258 CSASCII CSISOLATIN1 CSISOLATIN2 CSISOLATIN3 CSISOLATIN4 CSISOLATIN5 CSISOLATIN6
GEORGIAN-ACADEMY GEORGIAN-PS HP-ROMAN8 IBM037 IBM437 IBM819 IBM850 IBM852 IBM855 IBM857 IBM858
IBM860 IBM861 IBM862 IBM863 IBM864 IBM865 IBM866 IBM869 ISO-8859-1 ISO-8859-2 ISO-8859-3 ISO-8859-4
ISO-8859-5 ISO-8859-6 ISO-8859-7 ISO-8859-8 ISO-8859-9 ISO-8859-10 ISO-8859-11 ISO-8859-13
ISO-8859-14 ISO-8859-15 ISO-8859-16 ISO-IR-6 ISO-IR-100 ISO-IR-101 ISO-IR-109 ISO-IR-110 ISO-IR-126
ISO-IR-127 ISO-IR-138 ISO-IR-144 ISO-IR-148 ISO-IR-157 ISO-IR-166 ISO-IR-179 ISO-IR-199 ISO-IR-203
ISO-IR-226 ISO8859-1 ISO8859-2 ISO8859-3 ISO8859-4 ISO8859-5 ISO8859-6 ISO8859-7 ISO8859-8 ISO8859-9
ISO8859-10 ISO8859-11 ISO8859-13 ISO8859-14 ISO8859-15 ISO8859-16 ISO88591 ISO88592 ISO88593
ISO88594 ISO88595 ISO88596 ISO88597 ISO88598 ISO88599 ISO885910 ISO885911 ISO885913 ISO885914
ISO885915 ISO885916 ISO_646.IRV:1991 ISO_8859-1 ISO_8859-1:1987 ISO_8859-2 ISO_8859-2:1987
ISO_8859-3 ISO_8859-3:1988 ISO_8859-4 ISO_8859-4:1988 ISO_8859-5 ISO_8859-5:1988 ISO_8859-6
ISO_8859-6:1987 ISO_8859-7 ISO_8859-7:1987 ISO_8859-7:2003 ISO_8859-8 ISO_8859-8:1988 ISO_8859-9
ISO_8859-9:1989 ISO_8859-10 ISO_8859-10:1992 ISO_8859-14 ISO_8859-14:1998 ISO_8859-15
ISO_8859-15:1998 ISO_8859-16 ISO_8859-16:2001 KOI8-R KOI8-T KOI8-U KOI8R KOI8U L1 L2 L3 L4 L5 L6 L7
L8 L10 LATIN1 LATIN2 LATIN3 LATIN4 LATIN5 LATIN6 LATIN7 LATIN8 LATIN9 LATIN10 MAC MACINTOSH ROMAN8
TCVN5712-1 TCVN5712-1:1993 TIS-620 US-ASCII VISCII WINDOWS-1250 WINDOWS-1251 WINDOWS-1252
WINDOWS-1253 WINDOWS-1254 WINDOWS-1255 WINDOWS-1256 WINDOWS-1257 WINDOWS-1258
`.trim().split(/\s+/);
const widths = new Map<string, number>(singleByteLabels.map(label => [label, 1]));
for (const [width, labels] of [
  [1, 'UTF8 UTF-8'],
  [2, 'UTF16 UTF-16 UTF16LE UTF-16LE UTF16BE UTF-16BE'],
  [4, 'UTF32 UTF-32 UTF32LE UTF-32LE UTF32BE UTF-32BE'],
] as const) for (const label of labels.split(' ')) widths.set(label, width);

export const supportedTextCharsets = [...widths.keys()];
// GLib ignores ASCII spaces within a label, including quoted MIME labels.
const labelPattern = '[A-Za-z0-9][A-Za-z0-9._: -]*';
export const CHARSET_TEXT_MIME = new RegExp(`^text/plain\\s*;\\s*charset\\s*=\\s*(?:"${labelPattern}"|${labelPattern})\\s*$`, 'i');
const probedWidths = new Map<string, number | null>();
let probeCharset: (label: string) => boolean = () => false;

/** Shell supplies its native converter; pure helpers and tests need no GI imports. */
export function useTextCharsetProbe(probe: (label: string) => boolean): void {
  probeCharset = probe;
  probedWidths.clear();
}

export function textCharacterWidth(charset: string): number | null {
  if (charset.length > 128) return null;
  const label = charset.toUpperCase().replace(/ /g, '');
  if (!/^[A-Z0-9][A-Z0-9._:-]*$/.test(label)) return null;
  const known = widths.get(label);
  if (known !== undefined) return known;
  if (probedWidths.has(label)) return probedWidths.get(label)!;
  let width: number | null = null;
  try { if (probeCharset(label)) width = 1; } catch { /* an unsupported label is a cached refusal */ }
  if (probedWidths.size === 64) probedWidths.delete(probedWidths.keys().next().value!);
  probedWidths.set(label, width);
  return width;
}
