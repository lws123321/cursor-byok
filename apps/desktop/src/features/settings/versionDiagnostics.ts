import type { VersionDiagnostics } from "../../shared/native/appLifecycle";

export function formatVersionDiagnostics({ version, executablePath, updateRepository }: VersionDiagnostics): string {
  return `Version: ${version}\nExecutable: ${executablePath ?? "—"}\nUpdate repository: ${updateRepository ?? "—"}`;
}
