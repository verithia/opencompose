// Zoom is a command, so a pointer click can return focus to the editor.
// Keyboard and accessibility activations have no click count and keep focus.
export function focusAfterZoom(event: MouseEvent, viewport: HTMLElement | undefined) {
  if (event.detail > 0 && event.target instanceof Element && event.target.closest("button")) {
    viewport?.focus({ preventScroll: true });
  }
}

// A selected clip or note still needs focus for Tab, arrows and its menu.
// Only this uninterrupted pointer selection gives Space to the transport.
const pointerSelections = new WeakSet<HTMLElement>();

function clearSelection(this: HTMLElement) {
  pointerSelections.delete(this);
}

export function focusEditorSelection(event: MouseEvent & { currentTarget: HTMLButtonElement }) {
  const item = event.currentTarget;
  item.focus({ preventScroll: true });
  if (event.detail > 0 && document.activeElement === item) {
    pointerSelections.add(item);
    item.addEventListener("blur", clearSelection, { once: true });
  } else {
    pointerSelections.delete(item);
  }
}

export function isPointerSelection(item: HTMLElement) {
  return pointerSelections.has(item);
}
