export function avatarInitial(name: string): string {
  return (name.trim().charAt(0) || '?').toUpperCase();
}

export function avatarColor(name: string): string {
  let hash = 0;
  for (const char of name) hash = (hash * 31 + (char.codePointAt(0) ?? 0)) % 360;
  return `hsl(${hash} 45% 52%)`;
}
