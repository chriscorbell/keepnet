import { defaultKeymap } from '@codemirror/commands'
import { searchKeymap } from '@codemirror/search'

/**
 * The keys the text viewer gives CodeMirror. The default keymap's Escape collapses a selection,
 * which would swallow the Escape that should close quick look: with it removed, Escape closes the
 * search panel when one is open (the search keymap) and otherwise reaches quick look.
 */
export const viewerKeymap = [...searchKeymap, ...defaultKeymap.filter((binding) => binding.key !== 'Escape')]
