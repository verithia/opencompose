/**
 * Escape belongs to the topmost dialog. Close callbacks sit on a stack, so a
 * modal opened from another modal takes the key and the one below it stays.
 */
import { onCleanup, onMount } from "solid-js";
import { trackDialog } from "../stores/dialog";
export { dialogOpen } from "../stores/dialog";

const stack: (() => void)[] = [];

export function useTopmostEscape(close: () => void, canClose: () => boolean = () => true) {
  const entry = () => {
    if (canClose()) close();
  };
  onMount(() => {
    stack.push(entry);
    trackDialog();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.isComposing) return;
      if (stack[stack.length - 1] !== entry) return;
      event.preventDefault();
      event.stopPropagation();
      entry();
    };
    document.addEventListener("keydown", onKeyDown, true);
    onCleanup(() => {
      document.removeEventListener("keydown", onKeyDown, true);
      const index = stack.indexOf(entry);
      if (index >= 0) stack.splice(index, 1);
    });
  });
  return () => stack[stack.length - 1] === entry;
}
