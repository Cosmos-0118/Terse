# Your effects

Drop `.js` files in this folder to add your own effects. Each file is an ES module whose
default export is a function `(api, options) => { frame?, resize?, destroy? }`:

```js
export default function (api, options) {
  return {
    frame(dt, t) { /* draw with api.ctx; api.width / api.height are CSS pixels */ },
  };
}
```

Use one from any theme (`script.js`):

```js
import { fx } from 'https://sdk.terse.local/fx.js';
await fx.use('my-effect', { color: '255,255,255' });   // loads my-effect.js from here
```

A theme can also keep private effects in its own `effects/` folder; they are tried when no
file with that name exists here. See `example-pulse.js`.
