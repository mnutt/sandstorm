import type { Attachment } from 'svelte/attachments';

export function horizontalSwipe(onSwipe: (direction: 'left' | 'right') => void): Attachment<HTMLElement> {
  return element => {
    const controller = new AbortController();
    const options = { passive: true, signal: controller.signal };
    let start: Touch | undefined;
    element.addEventListener('touchstart', event => {
      start = event.touches.length === 1 ? event.touches[0] : undefined;
    }, options);
    element.addEventListener('touchcancel', () => { start = undefined; }, options);
    element.addEventListener('touchend', event => {
      const end = event.changedTouches[0];
      if (!start || start.identifier !== end.identifier) return;
      const dx = end.clientX - start.clientX;
      const dy = end.clientY - start.clientY;
      start = undefined;
      if (Math.abs(dx) < 50 || Math.abs(dx) < 2 * Math.abs(dy)) return;
      onSwipe(dx < 0 ? 'left' : 'right');
    }, options);
    return () => controller.abort();
  };
}
