// Sandstorm - Personal Cloud Sandbox
// Licensed under the Apache License, Version 2.0 (see LICENSE).

function mayFocusGrain(event) {
  return !event.relatedTarget || event.relatedTarget.matches?.("iframe.grain-frame");
}

// A grain behind a shell overlay can focus its own inputs as it loads.
// For cross-origin focus changes relatedTarget is null, and the browser
// updates activeElement only after blur has finished. Capture blur before
// the control's own handlers so they can check focus on the next turn.
export function keepOverlayFocus(event) {
  const control = event.target;
  const overlay = control.closest?.("body > .popup, [role=dialog]");
  if (!overlay || !mayFocusGrain(event)) {
    return;
  }

  const { selectionStart, selectionEnd, selectionDirection } = control;
  setTimeout(() => {
    const frame = document.activeElement;
    if (!control.isConnected || !frame?.matches("iframe.grain-frame") || overlay.contains(frame)) {
      return;
    }

    control.focus({ preventScroll: true });
    if (selectionStart != null) {
      control.setSelectionRange(selectionStart, selectionEnd, selectionDirection);
    }
  }, 0);
}

// For inline editors which commit on blur, let focus recovery finish first.
export function onOverlayBlur(event, commit) {
  const input = event.currentTarget;
  if (mayFocusGrain(event)) {
    setTimeout(() => {
      if (document.activeElement !== input) commit(input.value);
    }, 0);
  } else {
    commit(input.value);
  }
}
