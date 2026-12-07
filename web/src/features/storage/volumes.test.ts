import { describe, expect, it } from 'vitest'
import { grandTotal, staleReason, totalOf, usageOf } from './volumes'

const vol = (used: number, free: number, total: number) => ({ used_bytes: used, free_bytes: free, total_bytes: total })

describe('usageOf', () => {
  it('reads the numbers and the used share', () => {
    expect(usageOf(vol(600, 400, 1000))).toEqual({ used: 600, free: 400, total: 1000, ratio: 0.6, percent: 60, full: false })
  })
  it('turns to the warning above 90% only', () => {
    expect(usageOf(vol(900, 100, 1000)).full).toBe(false)
    expect(usageOf(vol(901, 99, 1000)).full).toBe(true)
    expect(usageOf(vol(1000, 0, 1000))).toMatchObject({ ratio: 1, percent: 100, full: true })
  })
  it('copes with a volume that reports nothing', () => {
    expect(usageOf(vol(0, 0, 0))).toMatchObject({ ratio: 0, percent: 0, full: false, total: 0 })
  })
  it('never lets the bar overflow', () => {
    expect(usageOf(vol(1200, 0, 1000)).ratio).toBe(1)
  })
})

describe('totals', () => {
  it('adds volumes up and takes the share of the sums', () => {
    expect(totalOf([vol(100, 100, 200), vol(900, 100, 1000)])).toMatchObject({ used: 1000, free: 200, total: 1200, percent: 83 })
  })
  it('sums every volume of every machine', () => {
    const t = grandTotal([{ volumes: [vol(50, 50, 100)] as never }, { volumes: [vol(150, 50, 200), vol(10, 90, 100)] as never }, { volumes: [] }])
    expect(t).toMatchObject({ used: 210, free: 190, total: 400 })
  })
  it('is empty without volumes', () => {
    expect(totalOf([])).toMatchObject({ used: 0, total: 0, ratio: 0, full: false })
  })
})

describe('staleReason', () => {
  it('says why numbers may be old', () => {
    expect(staleReason({ online: true, revoked: false })).toBeNull()
    expect(staleReason({ online: false, revoked: false })).toBe('Offline')
    expect(staleReason({ online: false, revoked: true })).toBe('Credential revoked')
  })
})
