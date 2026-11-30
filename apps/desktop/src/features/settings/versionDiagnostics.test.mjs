import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const nativeFile = (path) => readFileSync(new URL(`../../../src-tauri/${path}`, import.meta.url), "utf8");

test("diagnostics IPC is allowlisted only on the existing main-window loopback capability", () => {
  const capability = JSON.parse(nativeFile("capabilities/default.json"));
  assert.deepEqual(capability.windows, ["main"]);
  assert.deepEqual(capability.remote.urls, ["http://127.0.0.1:*", "http://localhost:*"]);
  assert.ok(capability.permissions.includes("allow-version-diagnostics"));
  assert.match(nativeFile("build.rs"), /"version_diagnostics"/);
  assert.match(nativeFile("src/desktop.rs"), /generate_handler!\[[^\]]*version_diagnostics/s);
});

test("support text copies only the displayed version, executable and update repository", async () => {
  const { formatVersionDiagnostics } = await import("./versionDiagnostics.ts");
  const diagnostics = { version: "3.2.1", executablePath: "D:\\Apps\\Cursor BYOK.exe", updateRepository: "fork/custom", apiKey: "private", headers: { authorization: "private" } };
  assert.equal(formatVersionDiagnostics(diagnostics), "Version: 3.2.1\nExecutable: D:\\Apps\\Cursor BYOK.exe\nUpdate repository: fork/custom");
});
