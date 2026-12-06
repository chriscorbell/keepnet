import { describe, expect, it } from 'vitest'
import { MAX_ZIP_URL, planZip } from './zipPlan'

const items = (n: number, dir = '/home/me/big') =>
  Array.from({ length: n }, (_, i) => ({ name: `file-${i}.txt`, path: `${dir}/file-${i}.txt` }))

describe('planZip', () => {
  it('names a single item after itself and several after the node', () => {
    expect(planZip('n', items(1))).toEqual({
      ok: true,
      href: '/api/v1/nodes/n/zip?path=%2Fhome%2Fme%2Fbig%2Ffile-0.txt&name=file-0.txt.zip',
      name: 'file-0.txt.zip',
    })
    const plan = planZip('n', items(2))
    expect(plan.ok && plan.name).toBe('n-files.zip')
  })

  it('zips the folder itself when every entry is selected', () => {
    const plan = planZip('n', items(5000), { path: '/home/me/big', total: 5000 })
    expect(plan).toEqual({ ok: true, href: '/api/v1/nodes/n/zip?path=%2Fhome%2Fme%2Fbig&name=big.zip', name: 'big.zip' })
  })

  it('does not zip the folder for a partial selection or at the root', () => {
    const partial = planZip('n', items(3), { path: '/home/me/big', total: 4 })
    expect(partial.ok && partial.name).toBe('n-files.zip')
    const root = planZip('n', items(3, ''), { path: '/', total: 3 })
    expect(root.ok && root.name).toBe('n-files.zip')
  })

  it('refuses a URL longer than the limit, and accepts one right under it', () => {
    expect(planZip('n', items(2000), { path: '/home/me/big', total: 9999 })).toEqual({ ok: false })
    let n = 1
    let plan = planZip('n', items(n))
    while (plan.ok && plan.href.length < MAX_ZIP_URL - 120) plan = planZip('n', items(++n))
    expect(plan.ok).toBe(true)
  })
})
