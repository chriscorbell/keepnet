import { useMemo } from 'react'
import { ApiError, describeError } from '../../api/client'
import { baseName, joinPath, parentPath } from '../../app/paths'
import { confirmDiscardEdits, editWithin } from '../../app/unsaved'
import type { ErrorBody, FileEntry, ItemResult, NodeSummary, TransferJob } from '../../proto/generated'
import { getKnownNodes } from '../nodes/nodes'
import { restoreTrash } from '../trash/api'
import type { TransferStore } from '../transfers/types'
import { createTransfer } from '../transfers/server'
import { useTransfers } from '../transfers/TransferProvider'
import * as api from './api'
import { clearClipboard, followMove, getClipboard, holdForMove, pasteDecision, releaseMove } from './clipboard'
import { notifyFolderChanged, notifyTrashChanged, publishChange } from './changes'
import { createConflictPolicy, runWithConflicts, type RunOutcome } from './conflicts'
import type { ConflictResolver } from './conflictTypes'
import { useConfirm, useConflictResolver, useNotices } from './FileOpsProvider'
import type { NoticeOptions } from './Notices'
import {
  UNDO_NOTICE_MS,
  canUndoRename,
  copiedMessage,
  movedBackMessage,
  movedMessage,
  namesLabel,
  planMoveBack,
  quote,
  renameUndoTakenMessage,
  renamedBackMessage,
  renamedMessage,
  restoredMessage,
  trashUndoOf,
  trashedMessage,
} from './undo'

/**
 * File operations with everything around them: jobs in the transfer panel, the conflict dialog,
 * the "can't trash, delete permanently?" prompt, audit-friendly batching, change notifications
 * and plain error notices. Every method reports its own errors as notices; `mkdir` and `rename`
 * also reject (with an ApiError) so inline editors can stay open.
 */
export interface FileOps {
  /**
   * Pastes the clipboard into `target` (cut = move, then clears the clipboard). Into another node
   * the hub does it: a verified copy, or a verified move for a cut.
   */
  paste(target: { node: string; dir: string }): Promise<void>
  /**
   * Copies or moves `entries` (on `node`) into `destDir`, on `destNode` (default: the same node).
   * Within a node this runs here, with a job in the panel; between nodes it starts a hub job
   * (the panel shows it through the hub's job list).
   */
  transfer(op: 'copy' | 'move', node: string, entries: readonly FileEntry[], destDir: string, destNode?: string): Promise<void>
  /** Sends to the trash; offers permanent deletion for items that can't be trashed. */
  trash(node: string, entries: readonly FileEntry[]): Promise<void>
  mkdir(node: string, dir: string, name: string): Promise<FileEntry>
  rename(node: string, entry: FileEntry, newName: string): Promise<FileEntry>
}

export interface FileOpsDeps {
  store: TransferStore
  resolver: ConflictResolver
  notices: { error(message: string): void; info(message: string, opts?: NoticeOptions): void }
  confirm: (q: { title: string; body: string; confirmLabel: string; danger?: boolean }) => Promise<boolean>
  /** The nodes as last listed (offline, capabilities), for checks before a paste goes to the hub. */
  nodes?: () => readonly NodeSummary[]
}

/** "“a.txt”" for one item, "3 items" for several. */
function itemsLabel(entries: readonly { name: string }[]): string {
  return namesLabel(entries.map((e) => e.name))
}

function destLabel(node: string, destDir: string): string {
  return baseName(destDir) || node
}

function errorBodyOf(e: unknown): ErrorBody {
  if (e instanceof ApiError) return { code: e.code === 'network' || e.code === 'bad_response' ? 'internal' : e.code, message: e.message }
  return { code: 'internal', message: e instanceof Error ? e.message : 'Something went wrong.' }
}

function failedResult(source: string, e: unknown): ItemResult {
  return { source, status: 'failed', error: errorBodyOf(e) }
}

/** A plain sentence for an item's failure. */
function describeBody(error: ErrorBody | undefined): string {
  if (!error) return 'Something went wrong.'
  return describeError(new ApiError(error.code, 0, error.message))
}

/** "3 items couldn't be copied: “a” (reason), “b” (reason) and 1 more." */
export function summarizeFailures(verb: string, failures: ReadonlyArray<{ name: string; error?: ErrorBody }>): string {
  const shown = failures.slice(0, 3).map((f) => `${quote(f.name)} (${describeBody(f.error).replace(/\.$/, '')})`)
  const more = failures.length - shown.length
  const subject = failures.length === 1 ? quote(failures[0]!.name) : `${failures.length} items`
  const list = failures.length === 1 ? ` ${describeBody(failures[0]!.error)}` : ` ${shown.join(', ')}${more > 0 ? ` and ${more} more` : ''}.`
  return `${subject} couldn't be ${verb}.${list}`
}

function uniqueParents(entries: readonly FileEntry[]): string[] {
  return [...new Set(entries.map((e) => parentPath(e.path)))]
}

/**
 * Runs `call` over chunks of at most one batch request each and joins the results in order. With
 * `out`, results land there as each batch answers, so a later batch that throws doesn't lose what
 * the earlier ones did.
 */
async function inBatches(
  paths: readonly string[],
  call: (paths: string[]) => Promise<{ results: ItemResult[] }>,
  out: ItemResult[] = [],
): Promise<ItemResult[]> {
  for (let i = 0; i < paths.length; i += api.MAX_BATCH_ITEMS) {
    const res = await call(paths.slice(i, i + api.MAX_BATCH_ITEMS))
    out.push(...res.results)
  }
  return out
}

/** What a copy or move within a node did: each item that went through, before and after. */
interface TransferResult {
  ok: boolean
  moved: Array<{ from: FileEntry; to: FileEntry }>
  /** The user stopped it (cancelled the job or a conflict question). */
  cancelled: boolean
}

export function createFileOps(deps: FileOpsDeps): FileOps {
  const { store, resolver, notices, confirm } = deps
  const nodesNow = deps.nodes ?? (() => [])

  /**
   * Copies or moves with a job in the transfer panel. `ok` is false when anything failed or the user
   * cancelled. Unless `offerUndo` is false (it is for the undo itself), a finished move says so with an
   * Undo button and a finished copy with a plain notice. `moved` are the items that went through, as they
   * are now.
   */
  async function runTransfer(
    op: 'copy' | 'move',
    node: string,
    entries: readonly FileEntry[],
    destDir: string,
    { offerUndo = true }: { offerUndo?: boolean } = {},
  ): Promise<TransferResult> {
    if (entries.length === 0) return { ok: true, moved: [], cancelled: false }
    // Moving the file that is open in the editor with unsaved changes would lose them.
    if (op === 'move' && editWithin(node, entries) && !(await confirmDiscardEdits())) return { ok: false, moved: [], cancelled: true }
    const word = op === 'copy' ? 'Copying' : 'Moving'
    let userCancelled = false
    let current: AbortController | null = null
    // Aborts when the job is cancelled, to withdraw a conflict question that is still on screen.
    const jobCancelled = new AbortController()
    const jobId = store.create(
      {
        kind: op,
        title: `${word} ${itemsLabel(entries)} to ${destLabel(node, destDir)}`,
        node,
        destDir,
        itemsTotal: entries.length,
      },
      {
        cancel() {
          userCancelled = true
          jobCancelled.abort()
          current?.abort()
        },
      },
    )
    store.update(jobId, { status: 'running' })

    const call = op === 'copy' ? api.copy : api.move
    const byPath = new Map(entries.map((e) => [e.path, e]))
    let doneCount = 0
    let skippedCount = 0
    let failedCount = 0
    /** Items that went through with Replace: whatever they replaced went to the trash. */
    const replaced = new Set<string>()

    // One request per item: the job shows progress and a cancel takes effect between items.
    const send = async (items: FileEntry[], mode: Parameters<typeof call>[1]['conflict']): Promise<ItemResult[]> => {
      const results: ItemResult[] = []
      for (const item of items) {
        if (userCancelled) break
        store.update(jobId, { currentItem: item.name })
        const ac = new AbortController()
        current = ac
        try {
          const res = await call(node, { sources: [item.path], dest_dir: destDir, conflict: mode }, ac.signal)
          const result = res.results[0] ?? failedResult(item.path, new Error('The node sent no answer for this item.'))
          if (mode === 'replace' && result.status === 'done') replaced.add(item.path)
          results.push(result)
        } catch (e) {
          if (userCancelled) break
          results.push(failedResult(item.path, e))
        } finally {
          current = null
        }
      }
      return results
    }

    const askResolver: ConflictResolver = async (info) => {
      store.update(jobId, { status: 'waiting' })
      try {
        return await resolver(info, jobCancelled.signal)
      } finally {
        store.update(jobId, { status: 'running' })
      }
    }

    let outcome: RunOutcome<FileEntry> | null = null
    try {
      outcome = await runWithConflicts(entries, {
        send,
        policy: createConflictPolicy(askResolver),
        isCancelled: () => userCancelled,
        describe: (item) => ({
          operation: op,
          node,
          destDir,
          name: item.name,
          incoming: { name: item.name, kind: item.kind, size: item.size, mtime_ms: item.mtime_ms, node, path: item.path },
        }),
        onResult: (_item, result) => {
          if (result.status === 'done') doneCount++
          else if (result.status === 'skipped') skippedCount++
          else failedCount++
          store.update(jobId, { itemsDone: doneCount, itemsSkipped: skippedCount, itemsFailed: failedCount })
        },
      })
    } catch (e) {
      const message = describeError(e)
      store.finish(jobId, 'failed', message)
      notices.error(`${word} ${itemsLabel(entries)} failed. ${message}`)
    }

    // Whatever got done is on disk: refresh the views, even after a failure or a cancel.
    notifyFolderChanged(node, destDir)
    if (op === 'move') {
      const moved = outcome?.done.map((d) => d.item) ?? []
      for (const dir of uniqueParents(moved)) notifyFolderChanged(node, dir)
      if (moved.some((e) => e.kind === 'dir')) publishChange({ kind: 'node', node })
    }
    if (!outcome) return { ok: false, moved: [], cancelled: userCancelled }

    store.update(jobId, { currentItem: null })
    const failures = outcome.failed.map((f) => ({ name: byPath.get(f.result.source)?.name ?? baseName(f.result.source), error: f.result.error }))
    const summary = failures.length > 0 ? summarizeFailures(op === 'copy' ? 'copied' : 'moved', failures) : null
    if (summary) notices.error(summary)
    if (userCancelled) {
      // `store.cancel` already marked the job cancelled.
    } else if (outcome.cancelled) {
      store.finish(jobId, 'cancelled', summary)
    } else if (failures.length > 0 && outcome.done.length + outcome.skipped.length === 0) {
      store.finish(jobId, 'failed', summary)
    } else {
      store.finish(jobId, 'done', summary)
    }
    const moved = outcome.done.map((d) => ({ from: d.item, to: d.result.entry ?? { ...d.item, path: joinPath(destDir, d.item.name) } }))
    if (offerUndo && outcome.done.length > 0 && !outcome.cancelled && !userCancelled) {
      const names = outcome.done.map((d) => d.item.name)
      // Moving back can't bring back a file that Replace sent to the trash, so those items aren't
      // part of the undo (the trash still has what they replaced).
      const undoable = outcome.done.filter((d) => !replaced.has(d.item.path))
      if (op === 'copy') notices.info(copiedMessage(names, destLabel(node, destDir)))
      else
        notices.info(
          movedMessage(names, destLabel(node, destDir)),
          undoable.length > 0 ? undoOffer(() => undoMove(node, undoable, destDir)) : undefined,
        )
    }
    return { ok: failures.length === 0 && !outcome.cancelled && !userCancelled, moved, cancelled: outcome.cancelled || userCancelled }
  }

  const undoOffer = (run: () => Promise<void>): NoticeOptions => ({ action: { label: 'Undo', run }, durationMs: UNDO_NOTICE_MS })

  /**
   * Moves what a move moved back to the folders it came from. A name that is taken there goes
   * through the conflict dialog; cancelling it stops the whole undo. An item that "Keep both" had
   * given a number gets its own name back once it is home (unless that name is taken by then).
   */
  async function undoMove(node: string, done: Parameters<typeof planMoveBack>[0], destDir: string): Promise<void> {
    const originalName = new Map<string, string>()
    for (const { item, result } of done) originalName.set(result.entry?.path ?? joinPath(destDir, item.name), item.name)
    const back: string[] = []
    for (const { dir, entries } of planMoveBack(done, destDir)) {
      const res = await runTransfer('move', node, entries, dir, { offerUndo: false })
      for (const { from, to } of res.moved) {
        const name = originalName.get(from.path) ?? to.name
        // Only when it came back under the name it had at the destination: a "Keep both" in the
        // move back was the user's own choice.
        if (name !== to.name && to.name === from.name) {
          try {
            await api.rename(node, { path: to.path, new_name: name })
            notifyFolderChanged(node, dir)
          } catch (e) {
            notices.error(e instanceof ApiError && e.code === 'conflict' ? renameUndoTakenMessage(name) : `Couldn't rename ${quote(to.name)} back. ${describeError(e)}`)
          }
        }
        back.push(name)
      }
      if (res.cancelled) break
    }
    if (back.length > 0) notices.info(movedBackMessage(back))
  }

  /**
   * Starts a copy or move between two nodes on the hub. The job lives there (it keeps going when
   * this tab closes) and shows up in the panel with the hub's job list; conflicts are asked about
   * by `ServerConflicts`. `ok` is true once the hub took the job.
   */
  async function runHubTransfer(
    op: 'copy' | 'move',
    node: string,
    entries: readonly FileEntry[],
    destNode: string,
    destDir: string,
  ): Promise<{ ok: boolean; job?: TransferJob }> {
    if (entries.length === 0) return { ok: true }
    if (op === 'move' && editWithin(node, entries) && !(await confirmDiscardEdits())) return { ok: false }
    try {
      const job = await createTransfer({
        kind: op,
        source_node: node,
        sources: entries.map((e) => e.path),
        dest_node: destNode,
        dest_dir: destDir,
        conflict: 'ask',
      })
      return { ok: true, job }
    } catch (e) {
      notices.error(`Couldn't start ${op === 'copy' ? 'copying' : 'moving'} ${itemsLabel(entries)} to ${destNode}. ${describeError(e)}`)
      return { ok: false }
    }
  }

  async function transfer(
    op: 'copy' | 'move',
    node: string,
    entries: readonly FileEntry[],
    destDir: string,
    destNode: string = node,
  ): Promise<void> {
    if (destNode !== node) await runHubTransfer(op, node, entries, destNode, destDir)
    else await runTransfer(op, node, entries, destDir)
  }

  async function paste(target: { node: string; dir: string }): Promise<void> {
    const clip = getClipboard()
    const decision = pasteDecision(clip, target, nodesNow())
    if (!decision.ok || !clip) {
      notices.info(decision.ok ? 'Nothing to paste.' : decision.reason)
      return
    }
    if (clip.node === target.node) {
      const { ok } = await runTransfer(decision.op, clip.node, clip.items, target.dir)
      // A cut that went through is spent; one that didn't stays so the user can try again.
      if (ok && clip.mode === 'cut' && getClipboard() === clip) clearClipboard()
      return
    }
    // A cut that goes to another node is spent when the hub's move succeeds, not when the hub takes
    // the job: it can still fail or be cancelled, and the cut must survive that. Until then it is
    // marked as moving, so pasting it again is refused instead of starting a second move.
    const held = clip.mode === 'cut' ? holdForMove(clip) : null
    const { ok, job } = await runHubTransfer(decision.op, clip.node, clip.items, target.node, target.dir)
    if (!held) return
    if (ok && job) followMove(held, job.id)
    else releaseMove(held)
  }

  async function trash(node: string, entries: readonly FileEntry[]): Promise<void> {
    if (entries.length === 0) return
    if (editWithin(node, entries) && !(await confirmDiscardEdits())) return
    const byPath = new Map(entries.map((e) => [e.path, e]))
    const nameOf = (source: string) => byPath.get(source)?.name ?? baseName(source)
    const problems: Array<{ name: string; error?: ErrorBody }> = []
    const trashedNames: string[] = []
    const trashedResults: ItemResult[] = []
    let deleted = 0
    // Filled batch by batch: if a later batch fails, what earlier ones trashed can still be undone.
    const results: ItemResult[] = []
    const cannot: string[] = []
    const takeTrashed = () => {
      for (const r of results.splice(0)) {
        if (r.status === 'done') {
          trashedNames.push(nameOf(r.source))
          trashedResults.push(r)
        } else if (r.error?.code === 'cannot_trash') cannot.push(r.source)
        else problems.push({ name: nameOf(r.source), error: r.error })
      }
    }
    try {
      await inBatches(
        entries.map((e) => e.path),
        (paths) => api.trash(node, { paths }),
        results,
      )
      takeTrashed()
      if (cannot.length > 0) {
        const names = cannot.map(nameOf)
        const shown = names.slice(0, 5).map((n) => `• ${n}`)
        if (names.length > shown.length) shown.push(`• and ${names.length - shown.length} more`)
        const yes = await confirm({
          title: 'Delete permanently?',
          body:
            `${names.length === 1 ? 'This item has' : 'These items have'} no trash on ${names.length === 1 ? 'its' : 'their'} drive, so ` +
            `deleting ${names.length === 1 ? 'it is' : 'them is'} permanent. This can't be undone.\n${shown.join('\n')}`,
          confirmLabel: 'Delete permanently',
          danger: true,
        })
        if (yes) {
          const gone = await inBatches(cannot, (paths) => api.deletePermanently(node, { paths }))
          for (const r of gone) {
            if (r.status === 'done') deleted++
            else problems.push({ name: nameOf(r.source), error: r.error })
          }
        }
      }
    } catch (e) {
      takeTrashed()
      notices.error(`Couldn't move ${itemsLabel(entries)} to the trash. ${describeError(e)}`)
    } finally {
      for (const dir of uniqueParents(entries)) notifyFolderChanged(node, dir)
      if (entries.some((e) => e.kind === 'dir')) publishChange({ kind: 'node', node })
      notifyTrashChanged(node)
    }
    if (problems.length > 0) notices.error(summarizeFailures('moved to the trash', problems))
    const message = trashedMessage(trashedNames, deleted)
    if (!message) return
    // Only what went to the trash can come back; items deleted for good can't.
    const undo = trashUndoOf(trashedResults)
    notices.info(message, undo ? undoOffer(() => undoTrash(node, undo)) : undefined)
  }

  /** Puts trashed items back with the trash's own restore, which never overwrites: a taken name gets a number. */
  async function undoTrash(node: string, undo: NonNullable<ReturnType<typeof trashUndoOf>>): Promise<void> {
    const restored: Array<{ from: string; to: string }> = []
    const problems: Array<{ name: string; error?: ErrorBody }> = []
    const dirs = new Set<string>()
    let folders = false
    try {
      const res = await restoreTrash(node, undo.ids)
      for (const r of res.results) {
        const item = undo.items.get(r.source)
        if (r.status === 'done') {
          restored.push({ from: item?.name ?? baseName(r.source), to: r.entry?.name ?? item?.name ?? baseName(r.source) })
          dirs.add(parentPath(r.entry?.path ?? item?.original_path ?? '/'))
          if ((r.entry?.kind ?? item?.kind) === 'dir') folders = true
        } else {
          problems.push({ name: item?.name ?? baseName(r.source), error: r.error })
        }
      }
    } catch (e) {
      notices.error(`Couldn't restore ${namesLabel([...undo.items.values()].map((i) => i.name))}. ${describeError(e)}`)
    } finally {
      for (const dir of dirs) notifyFolderChanged(node, dir)
      if (folders) publishChange({ kind: 'node', node })
      notifyTrashChanged(node)
    }
    if (problems.length > 0) notices.error(summarizeFailures('restored', problems))
    if (restored.length > 0) notices.info(restoredMessage(restored))
  }

  async function mkdir(node: string, dir: string, name: string): Promise<FileEntry> {
    const res = await api.mkdir(node, { path: joinPath(dir, name) })
    notifyFolderChanged(node, dir)
    return res.entry
  }

  async function rename(node: string, entry: FileEntry, newName: string): Promise<FileEntry> {
    const res = await api.rename(node, { path: entry.path, new_name: newName })
    notifyFolderChanged(node, parentPath(entry.path))
    if (entry.kind === 'dir') publishChange({ kind: 'node', node })
    if (canUndoRename(entry.name, res.entry.name)) {
      notices.info(renamedMessage(res.entry.name), undoOffer(() => undoRename(node, entry, res.entry)))
    }
    return res.entry
  }

  /** Renames back. If the old name has been taken since, say so and leave everything as it is. */
  async function undoRename(node: string, before: FileEntry, after: FileEntry): Promise<void> {
    if (editWithin(node, [after]) && !(await confirmDiscardEdits())) return
    try {
      await api.rename(node, { path: after.path, new_name: before.name })
    } catch (e) {
      notices.error(e instanceof ApiError && e.code === 'conflict' ? renameUndoTakenMessage(before.name) : `Couldn't undo the rename. ${describeError(e)}`)
      return
    }
    notifyFolderChanged(node, parentPath(after.path))
    if (after.kind === 'dir') publishChange({ kind: 'node', node })
    notices.info(renamedBackMessage(before.name))
  }

  return { paste, transfer, trash, mkdir, rename }
}

export function useFileOps(): FileOps {
  const { store } = useTransfers()
  const resolver = useConflictResolver()
  const notices = useNotices()
  const confirm = useConfirm()
  return useMemo(() => createFileOps({ store, resolver, notices, confirm, nodes: getKnownNodes }), [store, resolver, notices, confirm])
}
