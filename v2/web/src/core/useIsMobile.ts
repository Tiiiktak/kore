import { useEffect, useState } from 'react'

/**
 * Mobile shell breakpoint: narrow viewports (portrait phones / split-screen)
 * plus phones rotated to landscape (short viewport with a coarse pointer).
 * Keep in sync with the `md:` (768px) Tailwind breakpoint.
 */
export const MOBILE_MEDIA_QUERY = '(max-width: 767px), ((max-height: 500px) and (pointer: coarse))'

function queryMobile(): boolean {
  return typeof window !== 'undefined' && window.matchMedia(MOBILE_MEDIA_QUERY).matches
}

export function useIsMobile(): boolean {
  const [mobile, setMobile] = useState(queryMobile)
  useEffect(() => {
    const mq = window.matchMedia(MOBILE_MEDIA_QUERY)
    const onChange = (e: MediaQueryListEvent) => setMobile(e.matches)
    setMobile(mq.matches)
    mq.addEventListener('change', onChange)
    return () => mq.removeEventListener('change', onChange)
  }, [])
  return mobile
}
