const utf8 = new TextEncoder();
const byteLength = (s: string) => utf8.encode(s).length;
const LOCAL_OK = /^[A-Za-z0-9!#$%&'*+\-/=?^_`{|}~.]+$/;
const DOMAIN_LABEL = /^[\p{Alphabetic}\p{N}-]+$/u;

export function isValidEmail(s: string): boolean {
  const at = s.lastIndexOf("@");
  if (at < 0) return false;
  const local = s.slice(0, at);
  const domain = s.slice(at + 1);
  if (
    byteLength(s) > 254 ||
    local === "" ||
    byteLength(local) > 64 ||
    !LOCAL_OK.test(local) ||
    local.startsWith(".") ||
    local.endsWith(".") ||
    local.includes("..")
  ) {
    return false;
  }
  const labels = domain.split(".");
  if (labels.length < 2) return false;
  for (const l of labels) {
    if (l === "" || byteLength(l) > 63 || l.startsWith("-") || l.endsWith("-")) return false;
    if (!DOMAIN_LABEL.test(l)) return false;
  }
  const tld = labels.at(-1) ?? "";
  return /^.{2,}$/su.test(tld) && !/^[0-9]*$/.test(tld);
}
