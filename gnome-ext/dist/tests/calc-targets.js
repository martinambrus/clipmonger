import { existsSync, readFileSync } from 'node:fs';
export function extensionPackageRoot(moduleUrl) {
    // Source tests and compiled tests sit at different depths below the package.
    let root = new URL('.', moduleUrl);
    while (!existsSync(new URL('package.json', root))) {
        const parent = new URL('../', root);
        if (parent.href === root.href)
            throw new Error('Cannot find the extension package root');
        root = parent;
    }
    return root;
}
export function readCalcTargets(moduleUrl) {
    return readFileSync(new URL('tests/fixtures/calc-targets.txt', extensionPackageRoot(moduleUrl)), 'utf8')
        .trimEnd().split('\n').slice(1);
}
