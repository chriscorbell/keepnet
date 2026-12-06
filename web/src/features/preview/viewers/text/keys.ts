import { defaultKeymap, historyKeymap } from '@codemirror/commands'
import { searchKeymap } from '@codemirror/search'

/**
 * The keys the text viewer gives CodeMirror. The default keymap's Escape collapses a selection,
 * which would swallow the Escape that should close quick look: with it removed, Escape closes the
 * search panel when one is open (the search keymap) and otherwise reaches quick look.
 */
export const viewerKeymap = [...searchKeymap, ...defaultKeymap.filter((binding) => binding.key !== 'Escape')]

/** Extra keys while editing: undo and redo. (Mod-s is bound by the viewer, which knows how to save.) */
export const editKeymap = historyKeymap
