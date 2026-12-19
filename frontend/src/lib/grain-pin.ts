async function renderIcons(src: string) {
  const image = new Image();
  image.crossOrigin = 'anonymous';
  image.referrerPolicy = 'no-referrer';
  image.src = src;
  await image.decode();
  const canvas = document.createElement('canvas');
  return [192, 512].map(size => {
    canvas.width = canvas.height = size;
    const context = canvas.getContext('2d')!;
    context.fillStyle = 'white';
    context.fillRect(0, 0, size, size);
    const scale = size * 0.8 / Math.max(image.naturalWidth, image.naturalHeight);
    const width = image.naturalWidth * scale;
    const height = image.naturalHeight * scale;
    context.imageSmoothingQuality = 'high';
    context.drawImage(image, (size - width) / 2, (size - height) / 2, width, height);
    return { src: canvas.toDataURL(), sizes: size + 'x' + size, type: 'image/png' };
  });
}

async function shortcutIcons(pinIcon: string | undefined, icon: string) {
  // A stale or unavailable app-grid image should still yield a recognizable shortcut.
  for (const src of new Set([pinIcon, icon])) {
    if (!src) continue;
    try { return await renderIcons(src); } catch { /* Try the next source. */ }
  }
  return renderIcons('/pwa-512.png');
}

export async function prepareGrainPin(grainId: string, name: string, icon: string, pinIcon?: string) {
  const icons = await shortcutIcons(pinIcon, icon);
  const channel = new MessageChannel();
  try {
    return await new Promise<string>((resolve, reject) => {
      const timeout = setTimeout(() => reject(new Error('Pin request timed out')), 5000);
      channel.port1.onmessage = event => {
        clearTimeout(timeout);
        resolve(event.data);
      };
      void navigator.serviceWorker.ready.then(registration => {
        registration.active?.postMessage({
          type: 'prepareGrainPin', grainId, name, icons,
        }, [channel.port2]);
      }).catch(reject);
    });
  } finally {
    channel.port1.close();
  }
}
