//! 专为 Minecraft 离线 UUID 定制的零外部依赖 RFC 1321 MD5 摘要实现。
//!
//! 之所以不能直接调用 `uuid::Uuid::new_v3`，是因为标准 UUID v3 会在输入字节前额外拼接 16 字节的命名空间 UUID，
//! 而 Minecraft 服务端调用的 Java `UUID.nameUUIDFromBytes` 直接对裸 `"OfflinePlayer:<name>"` 算 MD5 再打 v3 版本位。

const SHIFTS: [[u32; 4]; 4] = [
    [7, 12, 17, 22],
    [5, 9, 14, 20],
    [4, 11, 16, 23],
    [6, 10, 15, 21],
];

const CONSTANTS: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

pub(super) fn digest(input: &[u8]) -> [u8; 16] {
    let mut state = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    let (blocks, tail) = input.as_chunks::<64>();
    for block in blocks {
        compress(&mut state, block);
    }

    let mut padding = [0; 128];
    let padded_len = if tail.len() < 56 { 64 } else { 128 };
    padding[..tail.len()].copy_from_slice(tail);
    padding[tail.len()] = 0x80;
    padding[padded_len - 8..padded_len]
        .copy_from_slice(&(input.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in padding[..padded_len].as_chunks::<64>().0 {
        compress(&mut state, block);
    }

    let mut result = [0; 16];
    for (bytes, word) in result.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_le_bytes();
    }
    result
}

fn compress(state: &mut [u32; 4], block: &[u8; 64]) {
    let words =
        std::array::from_fn::<_, 16, _>(|i| u32::from_le_bytes(block.as_chunks::<4>().0[i]));

    let [mut a, mut b, mut c, mut d] = *state;
    for (i, constant) in CONSTANTS.iter().enumerate() {
        let round = i / 16;
        let (mix, word_index) = match round {
            0 => ((b & c) | (!b & d), i),
            1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
            2 => (b ^ c ^ d, (3 * i + 5) % 16),
            _ => (c ^ (b | !d), (7 * i) % 16),
        };
        let rotated = a
            .wrapping_add(mix)
            .wrapping_add(*constant)
            .wrapping_add(words[word_index])
            .rotate_left(SHIFTS[round][i % 4]);
        (a, b, c, d) = (d, b.wrapping_add(rotated), b, c);
    }
    for (previous, value) in state.iter_mut().zip([a, b, c, d]) {
        *previous = previous.wrapping_add(value);
    }
}
