/**
 * One CSV field, quoted when it has to be.
 *
 * Spreadsheets run a cell that starts with `=`, `+`, `-`, `@`, tab or CR as a
 * formula, and these exports carry transcript text — whatever an agent once
 * read from a repo or a web page (L12 of the 2026-11-13 review). Such a field
 * gets a leading apostrophe, which spreadsheets read as "this is text" and do
 * not show. A plain number keeps its sign.
 */
export function csvField(value: string): string {
  const isNumber = /^[+-]?\d+(\.\d+)?$/.test(value)
  const text = !isNumber && /^[=+\-@\t\r]/.test(value) ? `'${value}` : value
  return /[",\n\r]/.test(text) ? `"${text.replace(/"/g, '""')}"` : text
}
