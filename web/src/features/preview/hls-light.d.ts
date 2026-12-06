// hls.js ships types for its full build only; the light build exports the same API.
declare module 'hls.js/light' {
  import Hls from 'hls.js'
  export * from 'hls.js'
  export default Hls
}
