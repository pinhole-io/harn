import { expect, test } from 'bun:test'

import {
  centeredListWindow,
  isEnterKey,
  isEscapeKey,
  isKeyboardRelease,
  movePickerIndex,
  pickerMovement,
  wrapPickerIndex,
} from './pickerNavigation'

test('keyboard helpers recognize only the existing aliases', () => {
  expect(isKeyboardRelease('release')).toBe(true)
  expect(isKeyboardRelease('press')).toBe(false)
  expect(isEscapeKey('escape')).toBe(true)
  expect(isEscapeKey('esc')).toBe(true)
  expect(isEscapeKey('return')).toBe(false)
  expect(isEnterKey('return')).toBe(true)
  expect(isEnterKey('enter')).toBe(true)
  expect(isEnterKey('linefeed')).toBe(true)
  expect(isEnterKey('kpenter')).toBe(false)
})

test('picker movement wraps at both ends', () => {
  expect(pickerMovement('up')).toBe(-1)
  expect(pickerMovement('down')).toBe(1)
  expect(pickerMovement('left')).toBeNull()
  expect(movePickerIndex(0, 3, -1)).toBe(2)
  expect(movePickerIndex(2, 3, 1)).toBe(0)
  expect(wrapPickerIndex(7, 3)).toBe(1)
  expect(wrapPickerIndex(4, 0)).toBe(0)
})

test('the centered list window stays within the list', () => {
  expect(centeredListWindow(0, 10, 5)).toEqual({ start: 0, end: 5 })
  expect(centeredListWindow(5, 10, 5)).toEqual({ start: 3, end: 8 })
  expect(centeredListWindow(9, 10, 5)).toEqual({ start: 5, end: 10 })
  expect(centeredListWindow(1, 3, 10)).toEqual({ start: 0, end: 3 })
  expect(centeredListWindow(0, 3, 0)).toEqual({ start: 0, end: 0 })
})
