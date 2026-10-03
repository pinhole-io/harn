let nextId = 1

export function newCommandId(): string {
  const id = `tui-${process.pid}-${nextId}`
  nextId += 1
  return id
}
