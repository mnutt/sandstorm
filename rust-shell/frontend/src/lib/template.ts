import { templateRequest } from './protocol';
import { tokenOptions, type TokenOptions } from './template-options';
const prefix = 'rustOfferTemplate:';
// Page/authentication boundaries clear stale credentials even when no grain is
// opened. Individual grain services must only remove their own live offers.
export function clearStoredTemplateOffers() {
  try { for (const key of Object.keys(sessionStorage)) if (key.startsWith(prefix)) sessionStorage.removeItem(key); }
  catch { /* A template request reports disabled storage without breaking the shell. */ }
}
export class TemplateOffers {
  private keys = new Map<string, number>();
  private cleanup?: ReturnType<typeof setTimeout>;
  private generation = 0;
  private queue: Promise<unknown> = Promise.resolve();
  private tokens = new Map<string, { since: number; promise: Promise<{token: string; host: string}> }>();
  clear() {
    ++this.generation;
    this.queue = Promise.resolve();
    this.tokens.clear();
    clearTimeout(this.cleanup);
    this.cleanup = undefined;
    for (const key of this.keys.keys()) { try { sessionStorage.removeItem(key); } catch { /* unavailable storage */ } }
    this.keys.clear();
  }
  private reap() {
    const now = Date.now();
    for (const [id, entry] of this.tokens) {
      if (entry.since + 150000 <= now) this.tokens.delete(id);
    }
    for (const [key, expires] of this.keys) {
      if (expires > now) continue;
      // The embedded offer page may have renewed its record since issuance.
      let current = 0;
      try { current = Number(JSON.parse(sessionStorage.getItem(key) || 'null')?.expires); }
      catch { /* Invalid or inaccessible records cannot renew an offer. */ }
      if (current > now) this.keys.set(key, current);
      else {
        try { sessionStorage.removeItem(key); } catch { /* Storage disabled. */ }
        this.keys.delete(key);
      }
    }
  }
  private scheduleCleanup() {
    if (this.cleanup !== undefined) return;
    this.cleanup = setTimeout(() => {
      this.cleanup = undefined;
      this.reap();
      if (this.tokens.size || this.keys.size) this.scheduleCleanup();
    }, 150000);
  }
  async render(input: unknown, title: string, issue: (options: TokenOptions) => Promise<{ token: string; host: string }>, document?: AbortSignal) {
    document?.throwIfAborted();
    this.reap();
    const call = templateRequest(input);
    const generation = this.generation;
    const options = tokenOptions(call);
    const key = JSON.stringify(options);
    let cached = this.tokens.get(key);
    if (!cached || Date.now() - cached.since >= 150000) {
      const promise = this.queue.then(() => {
        if (generation !== this.generation) throw new Error('Grain session closed.');
        return issue(options);
      });
      this.queue = promise.catch(() => {});
      cached = { since: Date.now(), promise };
      this.tokens.set(key, cached);
      const entry = cached;
      void promise.catch(() => { if (this.tokens.get(key) === entry) this.tokens.delete(key); });
    }
    const result = await cached.promise;
    document?.throwIfAborted();
    if (generation !== this.generation) throw new Error('Grain session closed.');
    const url = new URL(location.protocol + '//' + result.host);
    if (url.host !== result.host || url.username || url.password || !result.token) throw new Error('Invalid API host.');
    const slug = title.toLowerCase().trim().replace(/\s+/g, '-').replace(/[^\w-]+/g, '').replace(/--+/g, '-').replace(/^-+|-+$/g, '');
    const renderedTemplate = call.template.replace(/\$API_TOKEN/g, () => result.token)
      .replace(/\$API_HOST/g, () => result.host).replace(/\$GRAIN_TITLE_SLUG/g, () => slug);
    const id = crypto.randomUUID();
    const storageKey = prefix + id;
    const expires = Date.now() + 300000;
    sessionStorage.setItem(storageKey, JSON.stringify({ ...result, renderedTemplate, clipboardButton: call.clipboardButton,
      clientapp: call.clientapp?.toLowerCase(), color: call.style?.color, expires }));
    this.keys.set(storageKey, expires);
    this.scheduleCleanup();
    return location.origin + '/offer-template.html#' + id;
  }
}
