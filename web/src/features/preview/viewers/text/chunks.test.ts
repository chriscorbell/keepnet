import { describe, expect, it } from 'vitest'
import {
  ChunkDecoder,
  chunkFromResponse,
  looksBinary,
  parseContentRange,
  parseUnsatisfiedTotal,
} from './chunks'

const enc = new TextEncoder()

function streamOf(bytes: Uint8Array, pieceSize = 7): ReadableStream<Uint8Array> {
  let at = 0
  return new ReadableStream({
    pull(controller) {
      if (at >= bytes.length) return controller.close()
      controller.enqueue(bytes.subarray(at, at + pieceSize))
      at += pieceSize
    },
  })
}

function response(status: number, bytes: Uint8Array, headers: Record<string, string>): Response {
  return new Response(streamOf(bytes), { status, headers })
}

describe('parseContentRange', () => {
  it('parses a normal range', () => {
    expect(parseContentRange('bytes 0-524287/5242880')).toEqual({ start: 0, end: 524287, total: 5242880 })
    expect(parseContentRange('bytes 10-19/*')).toEqual({ start: 10, end: 19, total: null })
  })
  it('rejects garbage', () => {
    expect(parseContentRange(null)).toBeNull()
    expect(parseContentRange('')).toBeNull()
    expect(parseContentRange('items 0-1/2')).toBeNull()
    expect(parseContentRange('bytes 5-2/9')).toBeNull()
    expect(parseContentRange('bytes */9')).toBeNull()
  })
  it('parses unsatisfied ranges', () => {
    expect(parseUnsatisfiedTotal('bytes */1234')).toBe(1234)
    expect(parseUnsatisfiedTotal('bytes 0-1/2')).toBeNull()
  })
})

describe('chunkFromResponse', () => {
  const data = enc.encode('0123456789abcdefghij') // 20 bytes

  it('reads a 206 and takes the total from Content-Range', async () => {
    const res = response(206, data.subarray(5, 10), { 'content-range': 'bytes 5-9/20' })
    const chunk = await chunkFromResponse(res, 5, 5)
    expect(new TextDecoder().decode(chunk.bytes)).toBe('56789')
    expect(chunk).toMatchObject({ offset: 5, total: 20, done: false })
  })

  it('marks the last 206 as done', async () => {
    const res = response(206, data.subarray(15), { 'content-range': 'bytes 15-19/20' })
    const chunk = await chunkFromResponse(res, 15, 10)
    expect(chunk).toMatchObject({ offset: 15, total: 20, done: true })
  })

  it('handles a server that ignores Range (200): skips to the offset and trims', async () => {
    const res = response(200, data, { 'content-length': '20' })
    const chunk = await chunkFromResponse(res, 8, 4)
    expect(new TextDecoder().decode(chunk.bytes)).toBe('89ab')
    expect(chunk).toMatchObject({ offset: 8, total: 20, done: false })
  })

  it('200 at offset 0 covering the whole file is done', async () => {
    const res = response(200, data, { 'content-length': '20' })
    const chunk = await chunkFromResponse(res, 0, 100)
    expect(chunk.bytes.length).toBe(20)
    expect(chunk.done).toBe(true)
  })

  it('200 without Content-Length reports done only at the end of the stream', async () => {
    const res = response(200, data, {})
    const chunk = await chunkFromResponse(res, 10, 100)
    expect(new TextDecoder().decode(chunk.bytes)).toBe('abcdefghij')
    expect(chunk).toMatchObject({ total: null, done: true })
  })

  it('treats 416 as the end of the file', async () => {
    const res = new Response(null, { status: 416, headers: { 'content-range': 'bytes */20' } })
    const chunk = await chunkFromResponse(res, 20, 10)
    expect(chunk).toMatchObject({ total: 20, done: true })
    expect(chunk.bytes.length).toBe(0)
  })

  it('throws on other statuses', async () => {
    await expect(chunkFromResponse(new Response('no', { status: 404 }), 0, 10)).rejects.toMatchObject({
      status: 404,
    })
  })
})

describe('ChunkDecoder', () => {
  it('decodes characters split across chunk boundaries', () => {
    const text = 'héllo wörld — 日本語 😀 done'
    const bytes = enc.encode(text)
    for (let size = 1; size <= 6; size++) {
      const decoder = new ChunkDecoder()
      let out = ''
      for (let i = 0; i < bytes.length; i += size) {
        out += decoder.decode(bytes.subarray(i, Math.min(i + size, bytes.length)))
      }
      out += decoder.decode(new Uint8Array(0), true)
      expect(out).toBe(text)
    }
  })

  it('strips a leading BOM only once', () => {
    const decoder = new ChunkDecoder()
    const bytes = new Uint8Array([0xef, 0xbb, 0xbf, ...enc.encode('ab')])
    expect(decoder.decode(bytes.subarray(0, 2))).toBe('')
    expect(decoder.decode(bytes.subarray(2))).toBe('ab')
  })

  it('replaces invalid bytes instead of throwing', () => {
    const out = new ChunkDecoder().decode(new Uint8Array([0x61, 0xff, 0x62]), true)
    expect(out).toBe('a�b')
  })
})

describe('looksBinary', () => {
  it('accepts text, including multi-byte characters and a cut-off tail', () => {
    expect(looksBinary(enc.encode('plain text\nwith lines\t and tabs\r\n'))).toBe(false)
    const cut = enc.encode('日本語'.repeat(3000)).subarray(0, 8192)
    expect(looksBinary(cut)).toBe(false)
    expect(looksBinary(new Uint8Array(0))).toBe(false)
  })
  it('flags NUL bytes and mostly invalid data', () => {
    expect(looksBinary(new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x00, 0x00]))).toBe(true)
    expect(looksBinary(new Uint8Array(500).fill(0xff))).toBe(true)
    expect(looksBinary(new Uint8Array(500).fill(0x01))).toBe(true)
  })
})
