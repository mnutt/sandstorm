// Clicks inside a grain iframe don't bubble to the shell. Wait until focus
// settles so switching browser windows doesn't count as a click in the grain.
export function onFrameFocus(dismiss: () => void) {
  function checkFocus() {
    requestAnimationFrame(() => {
      if (document.activeElement instanceof HTMLIFrameElement) dismiss();
    });
  }
  window.addEventListener('blur', checkFocus);
  return () => window.removeEventListener('blur', checkFocus);
}
