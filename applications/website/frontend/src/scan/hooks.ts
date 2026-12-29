import { useCallback, useEffect, useRef, useState } from 'react'
import { api } from '../lib/api'

export interface Loaded<T> {
  data: T | undefined
  error: unknown
  loading: boolean
  refresh: () => void
}

/**
 * GET `path` from the API, again every `every` ms (0: once). `every` may
 * instead be worked out from the latest data, to stop when it cannot change. Polling pauses
 * while the tab is hidden and resumes, with a fresh fetch, when it is shown.
 * A failed refresh keeps the data already shown and reports the error.
 * `path` null waits; a new path starts empty.
 */
export function useApi<T>(path: string | null, every: number | ((data: T | undefined) => number) = 0): Loaded<T> {
  const [state, setState] = useState<{ path: string | null; data?: T; error?: unknown }>({ path })
  const [tick, setTick] = useState(0)
  const current = useRef(path)
  current.current = path
  const delay = useRef(every)
  delay.current = every
  const fixed = typeof every === 'number' ? every : -1

  const refresh = useCallback(() => setTick(t => t + 1), [])

  useEffect(() => {
    if (!path) return
    let stopped = false
    let timer: ReturnType<typeof setTimeout> | undefined
    let last: T | undefined
    const run = async () => {
      if (document.hidden) return
      try {
        last = await api<T>(path)
        if (!stopped && current.current === path) setState({ path, data: last })
      } catch (error) {
        if (!stopped && current.current === path) setState(s => ({ path, data: s.path === path ? s.data : undefined, error }))
      }
      const wait = typeof delay.current === 'number' ? delay.current : delay.current(last)
      if (!stopped && wait > 0) timer = setTimeout(run, wait)
    }
    const onVisible = () => {
      if (!document.hidden && !stopped) { clearTimeout(timer); void run() }
    }
    void run()
    document.addEventListener('visibilitychange', onVisible)
    return () => { stopped = true; clearTimeout(timer); document.removeEventListener('visibilitychange', onVisible) }
  }, [path, fixed, tick])

  const mine = state.path === path
  return {
    data: mine ? state.data : undefined,
    error: mine ? state.error : undefined,
    loading: Boolean(path) && (!mine || (state.data === undefined && state.error === undefined)),
    refresh,
  }
}

/** The current time, updated every `every` ms, for "12s ago" labels. */
export function useNow(every = 1000): number {
  const [now, setNow] = useState(() => Date.now() / 1000)
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now() / 1000), every)
    return () => clearInterval(id)
  }, [every])
  return now
}
