import { useMemo } from 'react'

// Minimal zero-dependency ISO/IEC 18004 Byte-mode QR Code encoder (ECC Level L, Versions 1..10,
// supports up to 271 UTF-8 bytes — plenty for pairing URLs).

const VERSION_CAPACITY_L = [0, 17, 32, 53, 78, 106, 134, 154, 192, 230, 271]
// [totalCodewords, ecPerBlock, numBlocksGroup1, dataPerBlockGroup1, numBlocksGroup2, dataPerBlockGroup2]
const RS_BLOCKS_L: Array<[number, number, number, number, number, number]> = [
  [0, 0, 0, 0, 0, 0],
  [26, 7, 1, 19, 0, 0],
  [44, 10, 1, 34, 0, 0],
  [70, 15, 1, 55, 0, 0],
  [100, 20, 1, 80, 0, 0],
  [134, 26, 1, 108, 0, 0],
  [172, 18, 2, 68, 0, 0],
  [196, 20, 2, 78, 0, 0],
  [242, 24, 2, 97, 0, 0],
  [292, 30, 2, 116, 0, 0],
  [346, 18, 2, 68, 2, 69],
]
const ALIGN_POS: number[][] = [
  [],
  [],
  [6, 18],
  [6, 22],
  [6, 26],
  [6, 30],
  [6, 34],
  [6, 22, 38],
  [6, 24, 42],
  [6, 26, 46],
  [6, 28, 50],
]
// Format info strings for ECC L (01) and masks 0..7 (15 bits, pre-masked with 0x5412)
const FORMAT_BITS_L = [0x77c4, 0x72f3, 0x7daa, 0x789d, 0x662f, 0x6318, 0x6c41, 0x6976]
const VERSION_BITS = [0, 0, 0, 0, 0, 0, 0, 0x07c94, 0x085bc, 0x09a99, 0x0a4d3]

const GF_EXP = new Uint8Array(512)
const GF_LOG = new Uint8Array(256)
{
  let x = 1
  for (let i = 0; i < 255; i++) {
    GF_EXP[i] = x
    GF_LOG[x] = i
    x <<= 1
    if (x & 0x100) x ^= 0x11d
  }
  for (let i = 255; i < 512; i++) GF_EXP[i] = GF_EXP[i - 255]
}

function gfMul(a: number, b: number): number {
  return a === 0 || b === 0 ? 0 : GF_EXP[GF_LOG[a] + GF_LOG[b]]
}

function rsGenerator(degree: number): Uint8Array {
  let poly: Uint8Array = new Uint8Array([1])
  for (let i = 0; i < degree; i++) {
    const next = new Uint8Array(poly.length + 1)
    const factor = GF_EXP[i]
    for (let j = 0; j < poly.length; j++) {
      next[j] ^= poly[j]
      next[j + 1] ^= gfMul(poly[j], factor)
    }
    poly = next
  }
  return poly
}

function rsRemainder(data: Uint8Array, ecLen: number): Uint8Array {
  const gen = rsGenerator(ecLen)
  const buf = new Uint8Array(data.length + ecLen)
  buf.set(data)
  for (let i = 0; i < data.length; i++) {
    const coef = buf[i]
    if (coef !== 0) {
      for (let j = 0; j < gen.length; j++) {
        buf[i + j] ^= gfMul(gen[j], coef)
      }
    }
  }
  return buf.slice(data.length)
}

function encodeQrMatrix(text: string): boolean[][] | null {
  const bytes = new TextEncoder().encode(text)
  let version = 0
  for (let v = 1; v <= 10; v++) {
    if (bytes.length <= VERSION_CAPACITY_L[v]) {
      version = v
      break
    }
  }
  if (!version) return null

  const [, ecLen, b1, d1, b2, d2] = RS_BLOCKS_L[version]
  const totalData = b1 * d1 + b2 * d2

  // Build bit buffer: Mode 0100 (byte), length (8 bits for v1..9, 16 bits for v10), data
  const bits: number[] = []
  const pushBits = (val: number, len: number) => {
    for (let i = len - 1; i >= 0; i--) bits.push((val >>> i) & 1)
  }
  pushBits(0b0100, 4)
  pushBits(bytes.length, version >= 10 ? 16 : 8)
  for (const b of bytes) pushBits(b, 8)
  const maxBits = totalData * 8
  pushBits(0, Math.min(4, maxBits - bits.length))
  while (bits.length % 8 !== 0) bits.push(0)
  const dataBytes = new Uint8Array(totalData)
  for (let i = 0; i < bits.length / 8; i++) {
    let v = 0
    for (let j = 0; j < 8; j++) v = (v << 1) | bits[i * 8 + j]
    dataBytes[i] = v
  }
  let padIdx = 0
  for (let i = bits.length / 8; i < totalData; i++) {
    dataBytes[i] = padIdx++ % 2 === 0 ? 0xec : 0x11
  }

  // Split into RS blocks & interleave
  const blocks: Uint8Array[] = []
  const ecs: Uint8Array[] = []
  let offset = 0
  for (let i = 0; i < b1; i++) {
    const blk = dataBytes.slice(offset, offset + d1)
    offset += d1
    blocks.push(blk)
    ecs.push(rsRemainder(blk, ecLen))
  }
  for (let i = 0; i < b2; i++) {
    const blk = dataBytes.slice(offset, offset + d2)
    offset += d2
    blocks.push(blk)
    ecs.push(rsRemainder(blk, ecLen))
  }
  const codewords: number[] = []
  const maxD = Math.max(d1, d2)
  for (let i = 0; i < maxD; i++) {
    for (const blk of blocks) if (i < blk.length) codewords.push(blk[i])
  }
  for (let i = 0; i < ecLen; i++) {
    for (const ec of ecs) codewords.push(ec[i])
  }

  // Build matrix
  const size = version * 4 + 17
  const mat: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false))
  const isFunc: boolean[][] = Array.from({ length: size }, () => Array<boolean>(size).fill(false))
  const setFunc = (r: number, c: number, dark: boolean) => {
    if (r < 0 || c < 0 || r >= size || c >= size) return
    mat[r][c] = dark
    isFunc[r][c] = true
  }

  // Finder patterns + separators
  const drawFinder = (r0: number, c0: number) => {
    for (let dr = -1; dr <= 7; dr++) {
      for (let dc = -1; dc <= 7; dc++) {
        const r = r0 + dr
        const c = c0 + dc
        if (r < 0 || c < 0 || r >= size || c >= size) continue
        const inOuter = dr >= 0 && dr <= 6 && dc >= 0 && dc <= 6
        const dark =
          inOuter &&
          (dr === 0 || dr === 6 || dc === 0 || dc === 6 || (dr >= 2 && dr <= 4 && dc >= 2 && dc <= 4))
        setFunc(r, c, dark)
      }
    }
  }
  drawFinder(0, 0)
  drawFinder(0, size - 7)
  drawFinder(size - 7, 0)

  // Timing patterns
  for (let i = 8; i < size - 8; i++) {
    if (!isFunc[6][i]) setFunc(6, i, i % 2 === 0)
    if (!isFunc[i][6]) setFunc(i, 6, i % 2 === 0)
  }

  // Alignment patterns
  const pos = ALIGN_POS[version]
  for (const r of pos) {
    for (const c of pos) {
      if (isFunc[r][c]) continue
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dark = Math.max(Math.abs(dr), Math.abs(dc)) !== 1
          setFunc(r + dr, c + dc, dark)
        }
      }
    }
  }

  // Reserve format & dark module
  for (let i = 0; i <= 8; i++) {
    if (i !== 6) {
      isFunc[8][i] = true
      isFunc[i][8] = true
    }
  }
  for (let i = 0; i < 8; i++) {
    isFunc[8][size - 1 - i] = true
    isFunc[size - 1 - i][8] = true
  }
  setFunc(size - 8, 8, true)

  // Version info for v >= 7
  if (version >= 7) {
    const vb = VERSION_BITS[version]
    for (let i = 0; i < 18; i++) {
      const bit = ((vb >>> i) & 1) === 1
      const r = Math.floor(i / 3)
      const c = size - 11 + (i % 3)
      setFunc(r, c, bit)
      setFunc(c, r, bit)
    }
  }

  // Place data bits with mask 0 ((r + c) % 2 === 0)
  const maskId = 0
  let bitIdx = 0
  const totalBits = codewords.length * 8
  let upward = true
  for (let col = size - 1; col > 0; col -= 2) {
    if (col === 6) col--
    for (let step = 0; step < size; step++) {
      const r = upward ? size - 1 - step : step
      for (let dc = 0; dc < 2; dc++) {
        const c = col - dc
        if (isFunc[r][c]) continue
        const bit =
          bitIdx < totalBits ? ((codewords[bitIdx >>> 3] >>> (7 - (bitIdx & 7))) & 1) === 1 : false
        bitIdx++
        mat[r][c] = (r + c) % 2 === 0 ? !bit : bit
      }
    }
    upward = !upward
  }

  // Write format info for mask 0
  const fmt = FORMAT_BITS_L[maskId]
  for (let i = 0; i <= 5; i++) mat[8][i] = ((fmt >>> (14 - i)) & 1) === 1
  mat[8][7] = ((fmt >>> 8) & 1) === 1
  mat[8][8] = ((fmt >>> 7) & 1) === 1
  mat[7][8] = ((fmt >>> 6) & 1) === 1
  for (let i = 0; i <= 5; i++) mat[5 - i][8] = ((fmt >>> (5 - i)) & 1) === 1
  for (let i = 0; i < 8; i++) mat[8][size - 1 - i] = ((fmt >>> i) & 1) === 1
  for (let i = 0; i < 7; i++) mat[size - 1 - i][8] = ((fmt >>> (14 - i)) & 1) === 1

  return mat
}

export function QrCodeSvg({
  value,
  size = 176,
  className,
}: {
  value: string
  size?: number
  className?: string
}) {
  const matrix = useMemo(() => encodeQrMatrix(value), [value])
  if (!matrix) {
    return (
      <div
        style={{ width: size, height: size }}
        className="flex items-center justify-center rounded-xl border border-border bg-muted/50 p-3 text-center text-xs text-muted-foreground"
      >
        链接过长，请直接复制 URL
      </div>
    )
  }
  const n = matrix.length
  const quiet = 2
  const vb = n + quiet * 2
  const rects: string[] = []
  for (let r = 0; r < n; r++) {
    for (let c = 0; c < n; c++) {
      if (matrix[r][c]) rects.push(`M${c + quiet},${r + quiet}h1v1h-1z`)
    }
  }
  return (
    <svg
      viewBox={`0 0 ${vb} ${vb}`}
      width={size}
      height={size}
      role="img"
      aria-label="手机配对二维码"
      shapeRendering="crispEdges"
      className={className}
    >
      <rect width={vb} height={vb} fill="#ffffff" rx="1.5" />
      <path d={rects.join('')} fill="#09090b" />
    </svg>
  )
}
