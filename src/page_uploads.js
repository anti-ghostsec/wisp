// Uploads from a file input that isn't in the page.
//
// Many sites make their upload button work this way: create an
// <input type=file>, click() it, and keep no reference to it. WebKit then
// throws the input away while the file picker is still open, and the file
// you choose goes nowhere: no error, no upload. Holding on to the input
// until the picker is done with it is all that's needed.
//
// Runs in the page's own world, since that is where the page calls click().
(() => {
  "use strict";
  // Only one picker is open at a time per page.
  let held = null;
  const connected = Object.getOwnPropertyDescriptor(Node.prototype, "isConnected").get;
  const type = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "type").get;
  const listen = EventTarget.prototype.addEventListener;
  const { apply } = Reflect;

  const hold = (input) => {
    try {
      // `type` throws for anything that isn't an input.
      if (apply(type, input, []) !== "file" || apply(connected, input, [])) return;
    } catch {
      return;
    }
    held = input;
    const done = () => {
      if (held === input) held = null;
    };
    apply(listen, input, ["change", done, { once: true }]);
    apply(listen, input, ["cancel", done, { once: true }]);
  };

  const wrap = (proto, name) => {
    const d = Object.getOwnPropertyDescriptor(proto, name);
    if (!d || typeof d.value !== "function") return;
    d.value = new Proxy(d.value, {
      apply(fn, self, args) {
        hold(self);
        return apply(fn, self, args);
      },
    });
    Object.defineProperty(proto, name, d);
  };
  wrap(HTMLElement.prototype, "click");
  wrap(HTMLInputElement.prototype, "showPicker");
})();
