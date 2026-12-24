// Pure-JS RFC 1950 (zlib) + RFC 1951 (deflate) synchronous inflater.
//
// Why this exists:
//   - Rust `kore-daemon` compresses every `KORESNP1` viewport snapshot > 512 bytes with RFC 1950 zlib.
//   - Many in-app WebViews (Baidu Infoflow / 如流, older Android WebView / X5, iOS WKWebView < 16.4)
//     either lack `DecompressionStream`, reject `'deflate'`, or deadlock on TransformStream writes.
//   - Running pure-JS inflate synchronously decodes 2-50 KB snapshots in <0.5 ms on every engine,
//     unlocking universal WebView compatibility and zero-microtask first-paint rendering.

interface HuffTable {
  counts: Uint16Array
  symbols: Uint16Array
  maxBits: number
}

const MAX_BITS = 15

const LEN_BASE = new Uint16Array([
  3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
  35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
])
const LEN_EXTRA = new Uint8Array([
  0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
  3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
])
const DIST_BASE = new Uint16Array([
  1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
  257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
])
const DIST_EXTRA = new Uint8Array([
  0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
  7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
])
const CL_ORDER = new Uint8Array([
  16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
])

function buildHuffTable(lengths: Uint8Array, numSymbols: number): HuffTable | null {
  const counts = new Uint16Array(MAX_BITS + 1)
  let maxBits = 0
  for (let i = 0; i < numSymbols; i++) {
    const len = lengths[i]
    if (len > MAX_BITS) return null
    if (len > 0) {
      counts[len]++
      if (len > maxBits) maxBits = len
    }
  }
  const offsets = new Uint16Array(MAX_BITS + 1)
  let total = 0
  for (let bits = 1; bits <= MAX_BITS; bits++) {
    offsets[bits] = total
    total += counts[bits]
  }
  const symbols = new Uint16Array(total)
  for (let sym = 0; sym < numSymbols; sym++) {
    const len = lengths[sym]
    if (len > 0) {
      symbols[offsets[len]++] = sym
    }
  }
  return { counts, symbols, maxBits }
}

const FIXED_LIT_TABLE: HuffTable = (() => {
  const lens = new Uint8Array(288)
  for (let i = 0; i <= 143; i++) lens[i] = 8
  for (let i = 144; i <= 255; i++) lens[i] = 9
  for (let i = 256; i <= 279; i++) lens[i] = 7
  for (let i = 280; i <= 287; i++) lens[i] = 8
  return buildHuffTable(lens, 288)!
})()

const FIXED_DIST_TABLE: HuffTable = (() => {
  const lens = new Uint8Array(32)
  lens.fill(5)
  return buildHuffTable(lens, 32)!
})()

function adler32(buf: Uint8Array, len: number): number {
  let s1 = 1
  let s2 = 0
  let i = 0
  while (i < len) {
    // Process in chunks of up to 5552 bytes before modulo 65521 to prevent 32-bit overflow
    const end = Math.min(len, i + 5552)
    while (i < end) {
      s1 += buf[i++]
      s2 += s1
    }
    s1 %= 65521
    s2 %= 65521
  }
  return ((s2 << 16) | s1) >>> 0
}

/**
 * Synchronously inflate an RFC 1950 zlib stream (`CMF + FLG + deflate + Adler32`).
 * Returns `null` on invalid/corrupted input, or throws `RangeError` if output exceeds `maxBytes`.
 */
export function inflateZlibSync(data: Uint8Array, maxBytes: number): Uint8Array | null {
  const len = data.byteLength
  if (len < 6) return null

  // Validate RFC 1950 header
  const cmf = data[0]
  const flg = data[1]
  if ((cmf & 0x0f) !== 8) return null // compression method must be deflate (8)
  if ((cmf >>> 4) > 7) return null // window size <= 32 KiB
  if (((cmf << 8) | flg) % 31 !== 0) return null // FCHECK
  if ((flg & 0x20) !== 0) return null // FDICT not supported

  const endData = len - 4 // last 4 bytes are big-endian Adler-32
  let bytePos = 2
  let bitBuf = 0
  let bitCnt = 0

  const readBits = (n: number): number => {
    while (bitCnt < n) {
      if (bytePos >= endData) return -1
      bitBuf |= data[bytePos++] << bitCnt
      bitCnt += 8
    }
    const val = bitBuf & ((1 << n) - 1)
    bitBuf >>>= n
    bitCnt -= n
    return val
  }

  const decodeSymbol = (table: HuffTable): number => {
    let code = 0
    let first = 0
    let index = 0
    for (let bits = 1; bits <= table.maxBits; bits++) {
      if (bitCnt === 0) {
        if (bytePos >= endData) return -1
        bitBuf = data[bytePos++]
        bitCnt = 8
      }
      code |= bitBuf & 1
      bitBuf >>>= 1
      bitCnt -= 1
      const count = table.counts[bits]
      if (code - count < first) {
        return table.symbols[index + (code - first)]
      }
      index += count
      first = (first + count) << 1
      code <<= 1
    }
    return -1
  }

  const limit = Math.max(0, maxBytes)
  let out = new Uint8Array(Math.min(Math.max(256, len * 3), Math.max(256, limit)))
  let outPos = 0

  const ensureCapacity = (need: number): void => {
    if (outPos + need > limit) {
      throw new RangeError(`inflateZlibSync output exceeded limit (${limit} bytes)`)
    }
    if (outPos + need <= out.byteLength) return
    let nextCap = out.byteLength
    while (nextCap < outPos + need) {
      nextCap = Math.min(limit, Math.max(nextCap * 2, outPos + need))
    }
    const next = new Uint8Array(nextCap)
    next.set(out.subarray(0, outPos))
    out = next
  }

  let bfinal = 0
  while (!bfinal) {
    bfinal = readBits(1)
    const btype = readBits(2)
    if (bfinal < 0 || btype < 0 || btype === 3) return null

    if (btype === 0) {
      // Stored (uncompressed) block: align to byte boundary
      bitBuf = 0
      bitCnt = 0
      if (bytePos + 4 > endData) return null
      const blockLen = data[bytePos] | (data[bytePos + 1] << 8)
      const nlen = data[bytePos + 2] | (data[bytePos + 3] << 8)
      bytePos += 4
      if ((blockLen ^ 0xffff) !== nlen) return null
      if (bytePos + blockLen > endData) return null
      ensureCapacity(blockLen)
      out.set(data.subarray(bytePos, bytePos + blockLen), outPos)
      bytePos += blockLen
      outPos += blockLen
      continue
    }

    let litTable: HuffTable
    let distTable: HuffTable

    if (btype === 1) {
      litTable = FIXED_LIT_TABLE
      distTable = FIXED_DIST_TABLE
    } else {
      const hlit = readBits(5)
      const hdist = readBits(5)
      const hclen = readBits(4)
      if (hlit < 0 || hdist < 0 || hclen < 0) return null
      const numLit = hlit + 257
      const numDist = hdist + 1
      const numCl = hclen + 4
      if (numLit > 286 || numDist > 30) return null

      const clLens = new Uint8Array(19)
      for (let i = 0; i < numCl; i++) {
        const v = readBits(3)
        if (v < 0) return null
        clLens[CL_ORDER[i]] = v
      }
      const clTable = buildHuffTable(clLens, 19)
      if (!clTable || clTable.maxBits === 0) return null

      const allLens = new Uint8Array(numLit + numDist)
      let idx = 0
      while (idx < allLens.length) {
        const sym = decodeSymbol(clTable)
        if (sym < 0) return null
        if (sym < 16) {
          allLens[idx++] = sym
        } else if (sym === 16) {
          if (idx === 0) return null
          const extra = readBits(2)
          if (extra < 0) return null
          const rep = extra + 3
          if (idx + rep > allLens.length) return null
          const prev = allLens[idx - 1]
          for (let r = 0; r < rep; r++) allLens[idx++] = prev
        } else if (sym === 17) {
          const extra = readBits(3)
          if (extra < 0) return null
          const rep = extra + 3
          if (idx + rep > allLens.length) return null
          idx += rep // already 0-filled
        } else if (sym === 18) {
          const extra = readBits(7)
          if (extra < 0) return null
          const rep = extra + 11
          if (idx + rep > allLens.length) return null
          idx += rep // already 0-filled
        } else {
          return null
        }
      }
      const lt = buildHuffTable(allLens.subarray(0, numLit), numLit)
      const dt = buildHuffTable(allLens.subarray(numLit, numLit + numDist), numDist)
      if (!lt || !dt) return null
      litTable = lt
      distTable = dt
    }

    // Inflate Huffman-coded symbols
    for (;;) {
      const sym = decodeSymbol(litTable)
      if (sym < 0) return null
      if (sym < 256) {
        ensureCapacity(1)
        out[outPos++] = sym
      } else if (sym === 256) {
        break // end of block
      } else {
        const lenIdx = sym - 257
        if (lenIdx < 0 || lenIdx >= LEN_BASE.length) return null
        const extraLen = LEN_EXTRA[lenIdx]
        const extraLenVal = extraLen > 0 ? readBits(extraLen) : 0
        if (extraLenVal < 0) return null
        const matchLen = LEN_BASE[lenIdx] + extraLenVal

        const distSym = decodeSymbol(distTable)
        if (distSym < 0 || distSym >= DIST_BASE.length) return null
        const extraDist = DIST_EXTRA[distSym]
        const extraDistVal = extraDist > 0 ? readBits(extraDist) : 0
        if (extraDistVal < 0) return null
        const dist = DIST_BASE[distSym] + extraDistVal
        if (dist > outPos) return null

        ensureCapacity(matchLen)
        let src = outPos - dist
        for (let k = 0; k < matchLen; k++) {
          out[outPos++] = out[src++]
        }
      }
    }
  }

  // Verify trailing big-endian Adler-32 checksum
  const expectedAdler =
    ((data[endData] << 24) |
      (data[endData + 1] << 16) |
      (data[endData + 2] << 8) |
      data[endData + 3]) >>>
    0
  const actualAdler = adler32(out, outPos)
  if (actualAdler !== expectedAdler) return null

  return out.subarray(0, outPos)
}
