import { useVisualViewport } from './useVisualViewport'

// Delegates to the unified `useVisualViewport` hook so both iOS Safari (`resizes-visual`)
// and Android Chrome (`interactive-widget=resizes-content`) report accurate soft-keyboard inset.
export function useKeyboardInset(): number {
  const { keyboardInset, keyboardOpen } = useVisualViewport()
  return keyboardOpen ? keyboardInset : 0
}
