import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";

import { expect, test } from "vite-plus/test";

const root = path.resolve(import.meta.dirname, "..");

function names(file: string, section: "dependencies" | "peerDependencies"): string[] {
  const parsed: unknown = JSON.parse(readFileSync(file, "utf8"));
  if (typeof parsed !== "object" || parsed === null) return [];
  const listed: unknown = Reflect.get(parsed, section);
  return typeof listed === "object" && listed !== null ? Object.keys(listed) : [];
}

function sources(dir: string, exts: string[]): string[] {
  return readdirSync(dir, { withFileTypes: true, recursive: true })
    .filter((e) => e.isFile() && exts.includes(path.extname(e.name)))
    .map((e) => path.join(e.parentPath, e.name));
}

test("every UI dependency is imported by the UI, or is a peer of one that is", () => {
  const deps = names(path.join(root, "package.json"), "dependencies");
  const code = sources(path.join(root, "src"), [".ts", ".tsx", ".css"])
    .map((file) => readFileSync(file, "utf8"))
    .join("\n");
  const peers = new Set(
    deps.flatMap((dep) =>
      names(path.join(root, "node_modules", dep, "package.json"), "peerDependencies"),
    ),
  );
  const unused = deps.filter((name) => {
    const escaped = name.replaceAll(/[.*+?^${}()|[\]\\/]/g, "\\$&");
    return !peers.has(name) && !new RegExp(`["'\`]${escaped}(/[^"'\`]*)?["'\`]`).test(code);
  });
  expect(unused).toEqual([]);
});

const TS_LAYERS: Record<string, readonly string[]> = {
  api: ["bindings"],
  state: ["api", "bindings"],
  commands: ["api", "state", "bindings"],
  components: ["api", "state", "commands", "bindings"],
  features: ["api", "state", "commands", "components", "bindings"],
};

const UI_PACKAGES = ["react", "sonner", "cmdk", "lucide-react", "@tiptap", "@tanstack"];

test("UI modules follow the strict api -> state -> commands -> components -> features DAG", () => {
  const srcRoot = path.join(root, "src");
  const violations: string[] = [];
  const featureEdges = new Map<string, Set<string>>();

  for (const file of sources(srcRoot, [".ts", ".tsx"])) {
    const rel = path.relative(srcRoot, file).replaceAll("\\", "/");
    const parts = rel.split("/");
    const layer = parts[0] ?? "";
    const allowed = TS_LAYERS[layer];
    if (!allowed) continue;
    const text = readFileSync(file, "utf8");
    for (const m of text.matchAll(/(?:import|export)\s+[\s\S]*?\s+from\s+["']([^"']+)["']/g)) {
      const spec = m[1];
      if (!spec) continue;
      if (!spec.startsWith(".")) {
        if (layer === "api" && UI_PACKAGES.some((p) => spec === p || spec.startsWith(`${p}/`))) {
          violations.push(`${rel} -> ${spec} (api must not import UI package)`);
        }
        continue;
      }
      const target = path.posix.normalize(path.posix.join(path.posix.dirname(rel), spec));
      const targetParts = target.split("/");
      const targetLayer = targetParts[0] ?? "";
      if (targetLayer !== layer && !allowed.includes(targetLayer)) {
        violations.push(`${rel} -> ${target} (${layer} cannot import ${targetLayer})`);
      }
      if (layer === "features" && targetLayer === "features") {
        const fromFeature = parts[1] ?? "";
        const toFeature = targetParts[1] ?? "";
        if (fromFeature && toFeature && fromFeature !== toFeature) {
          const edges = featureEdges.get(fromFeature) ?? new Set<string>();
          edges.add(toFeature);
          featureEdges.set(fromFeature, edges);
        }
      }
    }
  }

  for (const [a, targets] of featureEdges) {
    for (const b of targets) {
      if (featureEdges.get(b)?.has(a)) {
        violations.push(`features/${a} <-> features/${b} (circular feature dependency)`);
      }
    }
  }
  expect(violations).toEqual([]);
});
