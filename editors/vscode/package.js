// Creates a package that includes the binaries: node package.js [target] [directory of the binaries]
// By default, uses the release build, for the current platform. Targets are the ones of `vsce package --target`.
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");

const root = path.join(__dirname, "..", "..");
const target = process.argv[2] ?? `${process.platform}-${process.arch}`;
const source = path.resolve(process.argv[3] ?? path.join(root, "target", "release"));
const extension = target.startsWith("win32-") ? ".exe" : "";
const bin = path.join(__dirname, "bin");

fs.rmSync(bin, { recursive: true, force: true });
fs.mkdirSync(bin);
try {
  for (const name of ["jsfx-lint", "eel_pp"]) {
    // Also copies the permissions
    fs.copyFileSync(path.join(source, name + extension), path.join(bin, name + extension));
  }
  fs.copyFileSync(
    path.join(root, "THIRD_PARTY_LICENSES"),
    path.join(bin, "THIRD_PARTY_LICENSES"),
  );
  const vsce = require.resolve("@vscode/vsce/vsce");
  const output = `jsfx-lint-${target}.vsix`;
  execFileSync(process.execPath, [vsce, "package", "--target", target, "-o", output], {
    cwd: __dirname,
    stdio: "inherit",
  });
} finally {
  // Otherwise, they would be used when running the extension from this directory
  fs.rmSync(bin, { recursive: true, force: true });
}
