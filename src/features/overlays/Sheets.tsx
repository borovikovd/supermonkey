import { useChrome } from "../../state/chrome";
import { SettingsSheet } from "./SettingsSheet";
import { ShortcutsSheet } from "./ShortcutsSheet";
import { SplitsSheet } from "./SplitsSheet";

export function Sheets() {
  const sheet = useChrome((s) => s.sheet);
  if (sheet === "shortcuts") return <ShortcutsSheet />;
  if (sheet === "settings") return <SettingsSheet />;
  if (sheet === "splits") return <SplitsSheet />;
  return null;
}
