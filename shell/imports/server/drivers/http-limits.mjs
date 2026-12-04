// Match the C++ bridge: default Cap'n Proto message allowance, minus the RPC envelope.
export const RPC_BYTES = (8 * 1024 * 1024 - 256) * 8;

// Retain one growing buffer, regardless of how the upstream fragments a body.
export class BoundedBody {
  constructor(limit, tooLarge) {
    this.limit = limit;
    this.tooLarge = tooLarge;
    this.bytes = Buffer.alloc(0);
    this.length = 0;
  }

  append(value) {
    const size = Buffer.byteLength(value);
    const end = this.length + size;
    if (end > this.limit) throw this.tooLarge();
    if (end > this.bytes.length) {
      const capacity = Math.min(this.limit, Math.max(end, 4096, this.bytes.length * 2));
      const next = Buffer.allocUnsafe(capacity);
      this.bytes.copy(next, 0, 0, this.length);
      this.bytes = next;
    }

    if (typeof value === "string") this.bytes.write(value, this.length, size, "utf8");
    else this.bytes.set(value, this.length);
    this.length = end;
  }

  content() {
    return this.bytes.subarray(0, this.length);
  }
}
