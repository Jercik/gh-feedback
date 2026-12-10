export function isRepositorySlug(value: string): boolean {
  return /^(?!\.+\/)[\w.-]+\/(?!\.+$)[\w.-]+$/u.test(value);
}
