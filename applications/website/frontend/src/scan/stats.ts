import { createContext, useContext } from 'react'
import type { Loaded } from './hooks'
import type { Stats } from './types'

/** The node's headline numbers, fetched once by the layout for every page. */
export const StatsContext = createContext<Loaded<Stats> | null>(null)

export function useStats(): Loaded<Stats> {
  const stats = useContext(StatsContext)
  if (!stats) throw new Error('useStats outside the ThunderScan layout')
  return stats
}
