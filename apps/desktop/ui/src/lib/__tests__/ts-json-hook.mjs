import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

// Node v24 registerHooks loader supporting extensionless `.ts` imports and
// attribute-free `.json` ES imports used by Vite + TypeScript `resolveJsonModule`.
export function resolve(specifier, context, nextResolve) {
  if (
    (specifier.startsWith("./") || specifier.startsWith("../")) &&
    context.parentURL?.startsWith("file://")
  ) {
    const parentDir = path.dirname(fileURLToPath(context.parentURL));
    const candidate = path.resolve(parentDir, specifier);
    if (!path.extname(candidate)) {
      if (fs.existsSync(`${candidate}.ts`)) {
        return { url: pathToFileURL(`${candidate}.ts`).href, shortCircuit: true };
      }
      if (fs.existsSync(path.join(candidate, "index.ts"))) {
        return { url: pathToFileURL(path.join(candidate, "index.ts")).href, shortCircuit: true };
      }
    }
  }
  return nextResolve(specifier, context);
}

export function load(url, context, nextLoad) {
  if (url.startsWith("file://") && url.endsWith(".json")) {
    const raw = fs.readFileSync(fileURLToPath(url), "utf8");
    const parsed = JSON.parse(raw);
    return {
      format: "module",
      source: `export default ${JSON.stringify(parsed)};`,
      shortCircuit: true,
    };
  }
  return nextLoad(url, context);
}
