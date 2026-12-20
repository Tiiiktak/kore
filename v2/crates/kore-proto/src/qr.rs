//! Minimal zero-dependency ISO/IEC 18004 QR Code encoder (Byte mode, ECC Level L,
//! Versions 1..=14) with compact UTF-8 half-block terminal rendering.

/// Version metadata for ECC Level L:
/// `(version, total_data_codewords, ec_codewords_per_block, group1_blocks, group1_data, group2_blocks, group2_data, alignment_centers)`
struct VersionSpec {
    version: usize,
    total_data: usize,
    ec_per_block: usize,
    g1_blocks: usize,
    g1_data: usize,
    g2_blocks: usize,
    g2_data: usize,
    alignments: &'static [usize],
}

const VERSIONS_L: &[VersionSpec] = &[
    VersionSpec { version: 1, total_data: 19, ec_per_block: 7, g1_blocks: 1, g1_data: 19, g2_blocks: 0, g2_data: 0, alignments: &[] },
    VersionSpec { version: 2, total_data: 34, ec_per_block: 10, g1_blocks: 1, g1_data: 34, g2_blocks: 0, g2_data: 0, alignments: &[6, 18] },
    VersionSpec { version: 3, total_data: 55, ec_per_block: 15, g1_blocks: 1, g1_data: 55, g2_blocks: 0, g2_data: 0, alignments: &[6, 22] },
    VersionSpec { version: 4, total_data: 80, ec_per_block: 20, g1_blocks: 1, g1_data: 80, g2_blocks: 0, g2_data: 0, alignments: &[6, 26] },
    VersionSpec { version: 5, total_data: 108, ec_per_block: 26, g1_blocks: 1, g1_data: 108, g2_blocks: 0, g2_data: 0, alignments: &[6, 30] },
    VersionSpec { version: 6, total_data: 136, ec_per_block: 18, g1_blocks: 2, g1_data: 68, g2_blocks: 0, g2_data: 0, alignments: &[6, 34] },
    VersionSpec { version: 7, total_data: 156, ec_per_block: 20, g1_blocks: 2, g1_data: 78, g2_blocks: 0, g2_data: 0, alignments: &[6, 22, 38] },
    VersionSpec { version: 8, total_data: 194, ec_per_block: 24, g1_blocks: 2, g1_data: 97, g2_blocks: 0, g2_data: 0, alignments: &[6, 24, 42] },
    VersionSpec { version: 9, total_data: 232, ec_per_block: 30, g1_blocks: 2, g1_data: 116, g2_blocks: 0, g2_data: 0, alignments: &[6, 26, 46] },
    VersionSpec { version: 10, total_data: 274, ec_per_block: 18, g1_blocks: 2, g1_data: 68, g2_blocks: 2, g2_data: 69, alignments: &[6, 28, 50] },
    VersionSpec { version: 11, total_data: 324, ec_per_block: 20, g1_blocks: 4, g1_data: 81, g2_blocks: 0, g2_data: 0, alignments: &[6, 30, 54] },
    VersionSpec { version: 12, total_data: 370, ec_per_block: 24, g1_blocks: 2, g1_data: 92, g2_blocks: 2, g2_data: 93, alignments: &[6, 32, 58] },
    VersionSpec { version: 13, total_data: 428, ec_per_block: 26, g1_blocks: 4, g1_data: 107, g2_blocks: 0, g2_data: 0, alignments: &[6, 34, 62] },
    VersionSpec { version: 14, total_data: 461, ec_per_block: 30, g1_blocks: 3, g1_data: 115, g2_blocks: 1, g2_data: 116, alignments: &[6, 26, 46, 66] },
];

/// Render `data` as a scannable UTF-8 half-block QR code string suitable for terminals.
pub fn render_qr_utf8(data: &str) -> Option<String> {
    let matrix = encode_qr_matrix(data.as_bytes())?;
    let size = matrix.len();
    let quiet = 2usize;
    let total = size + quiet * 2;
    let get = |r: usize, c: usize| -> bool {
        if r < quiet || c < quiet || r >= size + quiet || c >= size + quiet {
            false
        } else {
            matrix[r - quiet][c - quiet]
        }
    };

    let mut out = String::new();
    let mut r = 0;
    while r < total {
        for c in 0..total {
            let top = get(r, c);
            let bot = if r + 1 < total { get(r + 1, c) } else { false };
            // Invert dark/light for dark terminals or use standard black-on-white:
            // Standard QR scanners read high contrast regardless, and using
            // white background (█ for light, ' ' for dark) renders crisp white quiet zone on dark terminals.
            let ch = match (!top, !bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
        r += 2;
    }
    Some(out)
}

/// Encode bytes into a boolean QR module matrix (`true` = dark module).
pub fn encode_qr_matrix(data: &[u8]) -> Option<Vec<Vec<bool>>> {
    let spec = VERSIONS_L.iter().find(|v| {
        let char_count_bits = if v.version <= 9 { 8 } else { 16 };
        let needed_bits = 4 + char_count_bits + data.len() * 8;
        needed_bits <= v.total_data * 8
    })?;

    // 1. Build bit stream: Byte mode (0100) + char count + payload + terminator + padding
    let mut bits: Vec<bool> = Vec::with_capacity(spec.total_data * 8);
    push_bits(&mut bits, 0b0100, 4);
    let count_bits = if spec.version <= 9 { 8 } else { 16 };
    push_bits(&mut bits, data.len() as u32, count_bits);
    for &b in data {
        push_bits(&mut bits, b as u32, 8);
    }
    let cap_bits = spec.total_data * 8;
    let term = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut pad_idx = 0usize;
    let pad_bytes = [0xECu8, 0x11u8];
    while bits.len() < cap_bits {
        push_bits(&mut bits, pad_bytes[pad_idx % 2] as u32, 8);
        pad_idx += 1;
    }

    let mut data_codewords = Vec::with_capacity(spec.total_data);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | u8::from(bit);
        }
        data_codewords.push(byte);
    }

    // 2. Split into blocks and compute Reed-Solomon ECC
    let mut blocks: Vec<Vec<u8>> = Vec::new();
    let mut ecs: Vec<Vec<u8>> = Vec::new();
    let mut offset = 0usize;
    let gen = rs_generator(spec.ec_per_block);
    for _ in 0..spec.g1_blocks {
        let blk = data_codewords[offset..offset + spec.g1_data].to_vec();
        offset += spec.g1_data;
        ecs.push(rs_remainder(&blk, &gen));
        blocks.push(blk);
    }
    for _ in 0..spec.g2_blocks {
        let blk = data_codewords[offset..offset + spec.g2_data].to_vec();
        offset += spec.g2_data;
        ecs.push(rs_remainder(&blk, &gen));
        blocks.push(blk);
    }

    // 3. Interleave data and EC codewords
    let mut final_bytes: Vec<u8> = Vec::new();
    let max_data_len = blocks.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..max_data_len {
        for blk in &blocks {
            if i < blk.len() {
                final_bytes.push(blk[i]);
            }
        }
    }
    for i in 0..spec.ec_per_block {
        for ec in &ecs {
            final_bytes.push(ec[i]);
        }
    }

    // 4. Construct module grid + function patterns
    let size = spec.version * 4 + 17;
    let mut modules = vec![vec![false; size]; size];
    let mut is_func = vec![vec![false; size]; size];

    place_finder(&mut modules, &mut is_func, 0, 0);
    place_finder(&mut modules, &mut is_func, 0, size - 7);
    place_finder(&mut modules, &mut is_func, size - 7, 0);

    // Timing patterns
    for i in 8..size - 8 {
        set_func(&mut modules, &mut is_func, 6, i, i % 2 == 0);
        set_func(&mut modules, &mut is_func, i, 6, i % 2 == 0);
    }

    // Alignment patterns
    for &r in spec.alignments {
        for &c in spec.alignments {
            if !is_func[r][c] {
                place_alignment(&mut modules, &mut is_func, r, c);
            }
        }
    }

    // Reserve format info + dark module
    for i in 0..9 {
        if i != 6 {
            is_func[8][i] = true;
            is_func[i][8] = true;
        }
    }
    for i in 0..8 {
        is_func[8][size - 1 - i] = true;
        is_func[size - 1 - i][8] = true;
    }
    set_func(&mut modules, &mut is_func, size - 8, 8, true);

    // Version info for version >= 7
    if spec.version >= 7 {
        place_version_info(&mut modules, &mut is_func, spec.version);
    }

    // 5. Place data bits zig-zag
    let mut bit_idx = 0usize;
    let total_bits = final_bytes.len() * 8;
    let mut col: isize = (size as isize) - 1;
    let mut upward = true;
    while col >= 1 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..size {
            let row = if upward { size - 1 - step } else { step };
            for dx in 0..=1 {
                let c = (col - dx) as usize;
                if !is_func[row][c] {
                    let dark = if bit_idx < total_bits {
                        ((final_bytes[bit_idx >> 3] >> (7 - (bit_idx & 7))) & 1) != 0
                    } else {
                        false
                    };
                    modules[row][c] = dark;
                    bit_idx += 1;
                }
            }
        }
        upward = !upward;
        col -= 2;
    }

    // 6. Pick best mask (0..8) by penalty score
    let mut best_mask = 0u8;
    let mut best_penalty = u32::MAX;
    let mut best_grid = modules.clone();
    for mask in 0..8u8 {
        let mut candidate = modules.clone();
        apply_mask(&mut candidate, &is_func, mask);
        place_format_info(&mut candidate, mask);
        let pen = penalty_score(&candidate);
        if pen < best_penalty {
            best_penalty = pen;
            best_mask = mask;
            best_grid = candidate;
        }
    }
    let _ = best_mask;
    Some(best_grid)
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn set_func(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], r: usize, c: usize, dark: bool) {
    modules[r][c] = dark;
    is_func[r][c] = true;
}

fn place_finder(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], r0: usize, c0: usize) {
    let size = modules.len() as isize;
    for dr in -1isize..=7 {
        for dc in -1isize..=7 {
            let r = r0 as isize + dr;
            let c = c0 as isize + dc;
            if r < 0 || c < 0 || r >= size || c >= size {
                continue;
            }
            let dist = (dr - 3).abs().max((dc - 3).abs());
            let dark = dist != 2 && dist != 4;
            set_func(modules, is_func, r as usize, c as usize, dark);
        }
    }
}

fn place_alignment(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], cr: usize, cc: usize) {
    for dr in -2isize..=2 {
        for dc in -2isize..=2 {
            let dist = dr.abs().max(dc.abs());
            let dark = dist != 1;
            set_func(
                modules,
                is_func,
                (cr as isize + dr) as usize,
                (cc as isize + dc) as usize,
                dark,
            );
        }
    }
}

fn place_format_info(modules: &mut [Vec<bool>], mask: u8) {
    // ECC Level L = 01
    let data = ((0b01u32) << 3) | (mask as u32);
    let mut rem = data;
    for _ in 0..10 {
        rem = (rem << 1) ^ ((rem >> 9) * 0x537);
    }
    let bits = ((data << 10) | rem) ^ 0x5412;
    let size = modules.len();
    for i in 0..6 {
        modules[i][8] = ((bits >> i) & 1) != 0;
    }
    modules[7][8] = ((bits >> 6) & 1) != 0;
    modules[8][8] = ((bits >> 7) & 1) != 0;
    modules[8][7] = ((bits >> 8) & 1) != 0;
    for i in 9..15 {
        modules[8][14 - i] = ((bits >> i) & 1) != 0;
    }
    for i in 0..8 {
        modules[8][size - 1 - i] = ((bits >> i) & 1) != 0;
    }
    for i in 8..15 {
        modules[size - 15 + i][8] = ((bits >> i) & 1) != 0;
    }
}

fn place_version_info(modules: &mut [Vec<bool>], is_func: &mut [Vec<bool>], version: usize) {
    let mut rem = version as u32;
    for _ in 0..12 {
        rem = (rem << 1) ^ ((rem >> 11) * 0x1F25);
    }
    let bits = ((version as u32) << 12) | rem;
    let size = modules.len();
    for i in 0..18 {
        let dark = ((bits >> i) & 1) != 0;
        let a = size - 11 + (i % 3);
        let b = i / 3;
        set_func(modules, is_func, a, b, dark);
        set_func(modules, is_func, b, a, dark);
    }
}

fn apply_mask(modules: &mut [Vec<bool>], is_func: &[Vec<bool>], mask: u8) {
    let size = modules.len();
    for r in 0..size {
        for c in 0..size {
            if is_func[r][c] {
                continue;
            }
            let invert = match mask {
                0 => (r + c) % 2 == 0,
                1 => r % 2 == 0,
                2 => c % 3 == 0,
                3 => (r + c) % 3 == 0,
                4 => (r / 2 + c / 3) % 2 == 0,
                5 => (r * c) % 2 + (r * c) % 3 == 0,
                6 => ((r * c) % 2 + (r * c) % 3) % 2 == 0,
                7 => ((r + c) % 2 + (r * c) % 3) % 2 == 0,
                _ => false,
            };
            if invert {
                modules[r][c] = !modules[r][c];
            }
        }
    }
}

fn penalty_score(grid: &[Vec<bool>]) -> u32 {
    let n = grid.len();
    let mut score = 0u32;
    // Rule 1: runs of 5+ same color
    for row in grid {
        let mut run = 1u32;
        for c in 1..n {
            if row[c] == row[c - 1] {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    for c in 0..n {
        let mut run = 1u32;
        for r in 1..n {
            if grid[r][c] == grid[r - 1][c] {
                run += 1;
                if run == 5 {
                    score += 3;
                } else if run > 5 {
                    score += 1;
                }
            } else {
                run = 1;
            }
        }
    }
    // Rule 2: 2x2 blocks
    for r in 0..n - 1 {
        for c in 0..n - 1 {
            let v = grid[r][c];
            if v == grid[r][c + 1] && v == grid[r + 1][c] && v == grid[r + 1][c + 1] {
                score += 3;
            }
        }
    }
    score
}

fn gf_mul(mut x: u8, mut y: u8) -> u8 {
    let mut z = 0u8;
    for _ in 0..8 {
        if (y & 1) != 0 {
            z ^= x;
        }
        let hi = (x & 0x80) != 0;
        x <<= 1;
        if hi {
            x ^= 0x1D; // GF(256) primitive polynomial 0x11D
        }
        y >>= 1;
    }
    z
}

fn rs_generator(degree: usize) -> Vec<u8> {
    let mut poly = vec![0u8; degree];
    poly[degree - 1] = 1;
    let mut root = 1u8;
    for _ in 0..degree {
        for j in 0..degree {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < degree {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    poly
}

fn rs_remainder(data: &[u8], gen: &[u8]) -> Vec<u8> {
    let mut rem = vec![0u8; gen.len()];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        *rem.last_mut().unwrap() = 0;
        for (r, &g) in rem.iter_mut().zip(gen.iter()) {
            *r ^= gf_mul(g, factor);
        }
    }
    rem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_pairing_uri_qr_cleanly() {
        let uri = "kore://pair?host=studio&addrs=https%3A%2F%2F192.0.2.10%3A8198&code=AbCdEfGhIjKlMnOpQrStUv&fp=sha256%3A0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mat = encode_qr_matrix(uri.as_bytes()).expect("encode qr");
        assert!(mat.len() >= 21 && (mat.len() - 17) % 4 == 0);
        let text = render_qr_utf8(uri).expect("render utf8 qr");
        assert!(text.lines().count() >= 15);
        assert!(text.contains('█') || text.contains('▀') || text.contains('▄'));
    }
}
