// ML-KEM-768 encapsulation (FIPS 203) for the shared-project hybrid upgrade
// (ADR-0271). The peer only encapsulates: the Host (Rust, RustCrypto ml-kem)
// generates the ephemeral key pair and decapsulates, so no secret key ever
// lives here. Each encapsulation key is used for exactly one connection.
// tests/hybrid.test.mjs checks every output byte against the Rust vectors in
// crates/muxdock-project-proto/tests/hybrid-v1.json.

const Q = 3329;
const N = 256;
const K = 3;
const ETA1 = 2;
const ETA2 = 2;
const DU = 10;
const DV = 4;
export const ENCAPSULATION_KEY_BYTES = 384 * K + 32;
export const CIPHERTEXT_BYTES = 32 * (DU * K + DV);

// --- Keccak-f[1600]: 25 lanes as 50 little-endian 32-bit halves ---------------

const ROUND_CONSTANTS = (() => {
  // FIPS 202 rc(t) from its 8-bit LFSR; RC[ir] sets bit 2^j - 1 to rc(j + 7 ir).
  const bits = [];
  let r = 1;
  for (let t = 0; t < 7 * 24; t += 1) {
    bits.push(r & 1);
    r <<= 1;
    if (r & 0x100) r ^= 0x171;
  }
  const constants = new Uint32Array(48);
  for (let round = 0; round < 24; round += 1) {
    for (let j = 0; j < 7; j += 1) {
      if (!bits[j + 7 * round]) continue;
      const position = (1 << j) - 1;
      constants[2 * round + (position >= 32 ? 1 : 0)] |= (1 << (position % 32)) >>> 0;
    }
  }
  return constants;
})();

const ROTATIONS = (() => {
  const offsets = new Array(25).fill(0);
  let x = 1;
  let y = 0;
  for (let t = 0; t < 24; t += 1) {
    offsets[x + 5 * y] = (((t + 1) * (t + 2)) / 2) % 64;
    [x, y] = [y, (2 * x + 3 * y) % 5];
  }
  return offsets;
})();

function rotate(lo, hi, n) {
  if (n === 0) return [lo, hi];
  if (n === 32) return [hi, lo];
  if (n < 32) return [((lo << n) | (hi >>> (32 - n))) >>> 0, ((hi << n) | (lo >>> (32 - n))) >>> 0];
  const m = n - 32;
  return [((hi << m) | (lo >>> (32 - m))) >>> 0, ((lo << m) | (hi >>> (32 - m))) >>> 0];
}

function keccakF(state) {
  const c = new Uint32Array(10);
  const b = new Uint32Array(50);
  for (let round = 0; round < 24; round += 1) {
    for (let x = 0; x < 5; x += 1) {
      c[2 * x] = state[2 * x] ^ state[2 * x + 10] ^ state[2 * x + 20] ^ state[2 * x + 30] ^ state[2 * x + 40];
      c[2 * x + 1] = state[2 * x + 1] ^ state[2 * x + 11] ^ state[2 * x + 21] ^ state[2 * x + 31] ^ state[2 * x + 41];
    }
    for (let x = 0; x < 5; x += 1) {
      const left = (x + 4) % 5;
      const [rlo, rhi] = rotate(c[2 * ((x + 1) % 5)], c[2 * ((x + 1) % 5) + 1], 1);
      const dlo = c[2 * left] ^ rlo;
      const dhi = c[2 * left + 1] ^ rhi;
      for (let y = 0; y < 5; y += 1) {
        state[2 * (x + 5 * y)] ^= dlo;
        state[2 * (x + 5 * y) + 1] ^= dhi;
      }
    }
    for (let x = 0; x < 5; x += 1) {
      for (let y = 0; y < 5; y += 1) {
        const lane = x + 5 * y;
        const target = y + 5 * ((2 * x + 3 * y) % 5);
        const [lo, hi] = rotate(state[2 * lane], state[2 * lane + 1], ROTATIONS[lane]);
        b[2 * target] = lo;
        b[2 * target + 1] = hi;
      }
    }
    for (let y = 0; y < 5; y += 1) {
      for (let x = 0; x < 5; x += 1) {
        const lane = x + 5 * y;
        const next = ((x + 1) % 5) + 5 * y;
        const after = ((x + 2) % 5) + 5 * y;
        state[2 * lane] = b[2 * lane] ^ (~b[2 * next] & b[2 * after]);
        state[2 * lane + 1] = b[2 * lane + 1] ^ (~b[2 * next + 1] & b[2 * after + 1]);
      }
    }
    state[0] ^= ROUND_CONSTANTS[2 * round];
    state[1] ^= ROUND_CONSTANTS[2 * round + 1];
  }
}

function xorByte(state, index, value) {
  state[(index >> 2)] ^= value << (8 * (index & 3));
}

function readByte(state, index) {
  return (state[index >> 2] >>> (8 * (index & 3))) & 0xff;
}

/** A Keccak sponge absorbed once and squeezed on demand (SHA-3 and SHAKE). */
class Sponge {
  constructor(rate, suffix, input) {
    this.rate = rate;
    this.state = new Uint32Array(50);
    let offset = 0;
    for (; offset + rate <= input.length; offset += rate) {
      for (let i = 0; i < rate; i += 1) xorByte(this.state, i, input[offset + i]);
      keccakF(this.state);
    }
    const tail = input.length - offset;
    for (let i = 0; i < tail; i += 1) xorByte(this.state, i, input[offset + i]);
    xorByte(this.state, tail, suffix);
    xorByte(this.state, rate - 1, 0x80);
    keccakF(this.state);
    this.position = 0;
  }

  squeeze(length) {
    const output = new Uint8Array(length);
    for (let i = 0; i < length; i += 1) {
      if (this.position === this.rate) {
        keccakF(this.state);
        this.position = 0;
      }
      output[i] = readByte(this.state, this.position);
      this.position += 1;
    }
    return output;
  }
}

export const sha3_256 = input => new Sponge(136, 0x06, input).squeeze(32);
export const sha3_512 = input => new Sponge(72, 0x06, input).squeeze(64);
export const shake128 = (input, length) => new Sponge(168, 0x1f, input).squeeze(length);
export const shake256 = (input, length) => new Sponge(136, 0x1f, input).squeeze(length);

// --- ML-KEM-768 encapsulation ---------------------------------------------------

const mod = value => ((value % Q) + Q) % Q;

function bitReverse7(value) {
  let result = 0;
  for (let i = 0; i < 7; i += 1) result |= ((value >> i) & 1) << (6 - i);
  return result;
}

function power(base, exponent) {
  let result = 1;
  for (let i = 0; i < exponent; i += 1) result = (result * base) % Q;
  return result;
}

const ZETAS = Array.from({ length: 128 }, (_, i) => power(17, bitReverse7(i)));
const GAMMAS = Array.from({ length: 128 }, (_, i) => power(17, 2 * bitReverse7(i) + 1));

function ntt(input) {
  const f = Int32Array.from(input);
  let i = 1;
  for (let length = 128; length >= 2; length /= 2) {
    for (let start = 0; start < N; start += 2 * length) {
      const zeta = ZETAS[i];
      i += 1;
      for (let j = start; j < start + length; j += 1) {
        const t = (zeta * f[j + length]) % Q;
        f[j + length] = mod(f[j] - t);
        f[j] = (f[j] + t) % Q;
      }
    }
  }
  return f;
}

function inverseNtt(input) {
  const f = Int32Array.from(input);
  let i = 127;
  for (let length = 2; length <= 128; length *= 2) {
    for (let start = 0; start < N; start += 2 * length) {
      const zeta = ZETAS[i];
      i -= 1;
      for (let j = start; j < start + length; j += 1) {
        const t = f[j];
        f[j] = (t + f[j + length]) % Q;
        f[j + length] = (zeta * mod(f[j + length] - t)) % Q;
      }
    }
  }
  for (let j = 0; j < N; j += 1) f[j] = (f[j] * 3303) % Q;
  return f;
}

function multiplyNtts(f, g) {
  const h = new Int32Array(N);
  for (let i = 0; i < 128; i += 1) {
    const [a0, a1, b0, b1] = [f[2 * i], f[2 * i + 1], g[2 * i], g[2 * i + 1]];
    h[2 * i] = (((a0 * b0) % Q) + ((((a1 * b1) % Q) * GAMMAS[i]) % Q)) % Q;
    h[2 * i + 1] = (((a0 * b1) % Q) + ((a1 * b0) % Q)) % Q;
  }
  return h;
}

function add(f, g) {
  const h = new Int32Array(N);
  for (let i = 0; i < N; i += 1) h[i] = (f[i] + g[i]) % Q;
  return h;
}

function byteEncode(values, bits) {
  const output = new Uint8Array((N * bits) / 8);
  let bit = 0;
  for (const value of values) {
    for (let j = 0; j < bits; j += 1, bit += 1) {
      if ((value >> j) & 1) output[bit >> 3] |= 1 << (bit & 7);
    }
  }
  return output;
}

function byteDecode(bytes, bits) {
  const values = new Int32Array(N);
  let bit = 0;
  for (let i = 0; i < N; i += 1) {
    let value = 0;
    for (let j = 0; j < bits; j += 1, bit += 1) value |= ((bytes[bit >> 3] >> (bit & 7)) & 1) << j;
    values[i] = bits === 12 ? value % Q : value;
  }
  return values;
}

// round(2^d x / q) and round(q y / 2^d), halves rounding up (FIPS 203 4.2.1).
const compress = (values, bits) => values.map(x => Math.floor((x * (1 << bits) + (Q - 1) / 2) / Q) % (1 << bits));
const decompress = (values, bits) => values.map(y => Math.floor((y * Q + (1 << (bits - 1))) / (1 << bits)));

function sampleNtt(seed) {
  const xof = new Sponge(168, 0x1f, seed);
  const a = new Int32Array(N);
  let j = 0;
  while (j < N) {
    const [c0, c1, c2] = xof.squeeze(3);
    const d1 = c0 + 256 * (c1 % 16);
    const d2 = Math.floor(c1 / 16) + 16 * c2;
    if (d1 < Q) { a[j] = d1; j += 1; }
    if (d2 < Q && j < N) { a[j] = d2; j += 1; }
  }
  return a;
}

function samplePolyCbd(bytes, eta) {
  const f = new Int32Array(N);
  const bit = index => (bytes[index >> 3] >> (index & 7)) & 1;
  for (let i = 0; i < N; i += 1) {
    let x = 0;
    let y = 0;
    for (let j = 0; j < eta; j += 1) {
      x += bit(2 * i * eta + j);
      y += bit(2 * i * eta + eta + j);
    }
    f[i] = mod(x - y);
  }
  return f;
}

const prf = (eta, seed, counter) => {
  const input = new Uint8Array(33);
  input.set(seed);
  input[32] = counter;
  return shake256(input, 64 * eta);
};

function encrypt(encapsulationKey, message, randomness) {
  const tHat = Array.from({ length: K }, (_, i) => byteDecode(encapsulationKey.subarray(384 * i, 384 * (i + 1)), 12));
  const rho = encapsulationKey.subarray(384 * K);
  // Â[i][j] = SampleNTT(rho || j || i).
  const matrix = (i, j) => {
    const seed = new Uint8Array(34);
    seed.set(rho);
    seed[32] = j;
    seed[33] = i;
    return sampleNtt(seed);
  };
  let counter = 0;
  const y = [];
  for (let i = 0; i < K; i += 1, counter += 1) y.push(samplePolyCbd(prf(ETA1, randomness, counter), ETA1));
  const e1 = [];
  for (let i = 0; i < K; i += 1, counter += 1) e1.push(samplePolyCbd(prf(ETA2, randomness, counter), ETA2));
  const e2 = samplePolyCbd(prf(ETA2, randomness, counter), ETA2);
  const yHat = y.map(ntt);
  const u = [];
  for (let i = 0; i < K; i += 1) {
    // (Â^T ŷ)[i] = sum_j Â[j][i] ŷ[j].
    let sum = new Int32Array(N);
    for (let j = 0; j < K; j += 1) sum = add(sum, multiplyNtts(matrix(j, i), yHat[j]));
    u.push(add(inverseNtt(sum), e1[i]));
  }
  let tSum = new Int32Array(N);
  for (let j = 0; j < K; j += 1) tSum = add(tSum, multiplyNtts(tHat[j], yHat[j]));
  const mu = decompress(byteDecode(message, 1), 1);
  const v = add(add(inverseNtt(tSum), e2), mu);
  const ciphertext = new Uint8Array(CIPHERTEXT_BYTES);
  u.forEach((polynomial, i) => ciphertext.set(byteEncode(compress(polynomial, DU), DU), 32 * DU * i));
  ciphertext.set(byteEncode(compress(v, DV), DV), 32 * DU * K);
  return ciphertext;
}

/**
 * ML-KEM-768 encapsulation to `encapsulationKey` with the 32 random bytes
 * `message`. Rejects keys that fail the FIPS 203 type and modulus checks.
 */
export function encapsulate(encapsulationKey, message) {
  if (!(encapsulationKey instanceof Uint8Array) || encapsulationKey.length !== ENCAPSULATION_KEY_BYTES ||
      !(message instanceof Uint8Array) || message.length !== 32) {
    throw new Error("ML-KEM encapsulation input is malformed.");
  }
  for (let i = 0; i < K; i += 1) {
    const encoded = encapsulationKey.subarray(384 * i, 384 * (i + 1));
    const reencoded = byteEncode(byteDecode(encoded, 12), 12);
    if (reencoded.some((byte, index) => byte !== encoded[index])) throw new Error("ML-KEM encapsulation key is invalid.");
  }
  const seed = new Uint8Array(64);
  seed.set(message);
  seed.set(sha3_256(encapsulationKey), 32);
  const derived = sha3_512(seed);
  const sharedSecret = derived.slice(0, 32);
  const ciphertext = encrypt(encapsulationKey, message, derived.subarray(32));
  derived.fill(0);
  seed.fill(0);
  return { ciphertext, sharedSecret };
}
