// Resolve Shell imports to the in-memory fixture, keeping ordinary modules real.
export async function resolve(specifier: string, context: object, next: (specifier: string, context: object) => Promise<object>): Promise<object> {
  if (specifier.startsWith('gi://')) {
    const name = specifier.slice(5).split('?')[0];
    return { url: `data:text/javascript,export default globalThis.__captureShell.${name}`, shortCircuit: true };
  }
  return next(specifier, context);
}
