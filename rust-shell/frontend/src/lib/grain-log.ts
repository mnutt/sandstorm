// Logs can split an ANSI color/style sequence anywhere, including after ESC.
// Keep incomplete parameters until the terminating byte identifies the sequence.
export class LogText {
  private decoder = new TextDecoder();
  private escape = false;
  private csi: string | null = null;

  decode(chunk?: Uint8Array): string {
    const text = this.decoder.decode(chunk, {stream: chunk !== undefined});
    const output: string[] = [];
    const controls = /[\x1b\u009b]/g;
    const parameters = /[0-9;:]*/y;
    let i = 0;
    while (i < text.length) {
      if (this.escape) {
        this.escape = false;
        if (text[i] === '[') {
          this.csi = '\x1b[';
          i++;
        } else {
          output.push('\x1b');
        }
      } else if (this.csi) {
        parameters.lastIndex = i;
        const run = parameters.exec(text)![0];
        this.csi += run;
        // Treat an overlong control sequence as literal text so it cannot
        // accumulate indefinitely across reads.
        if (this.csi.length > 4096) {
          output.push(this.csi);
          this.csi = null;
          i += run.length;
          continue;
        }
        i += run.length;
        if (i === text.length) break;
        if (text[i] === 'm') i++;
        else output.push(this.csi); // Preserve non-SGR sequences literally.
        this.csi = null;
      } else {
        controls.lastIndex = i;
        const next = controls.exec(text);
        if (!next) {
          output.push(text.slice(i));
          break;
        }
        output.push(text.slice(i, next.index));
        i = controls.lastIndex;
        if (next[0] === '\x1b') this.escape = true;
        else this.csi = next[0];
      }
    }
    if (chunk === undefined) {
      if (this.escape) output.push('\x1b');
      if (this.csi) output.push(this.csi);
      this.escape = false;
      this.csi = null;
    }
    return output.join('');
  }
}
