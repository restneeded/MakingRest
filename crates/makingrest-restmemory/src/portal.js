"use strict";

// A bundle is untrusted and can be tiny but huge when it is unpacked.
const MAX_CHARACTERS = 16 * 1024 * 1024;

function unhex(text) {
  const bytes = new Uint8Array(text.length / 2);
  for (let at = 0; at < bytes.length; at += 1) {
    bytes[at] = parseInt(text.slice(2 * at, 2 * at + 2), 16);
  }
  return bytes;
}

async function show(output, note) {
  const bytes = unhex(output.dataset.hex);
  let stream = new Blob([bytes]).stream();
  // Older installations answer with plain JSON.
  if (bytes[0] === 0x1f && bytes[1] === 0x8b) {
    stream = stream.pipeThrough(new DecompressionStream("gzip"));
  }
  const reader = stream.pipeThrough(new TextDecoderStream()).getReader();
  let text = "";
  let problem = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      text += value;
      if (text.length > MAX_CHARACTERS) {
        text = text.slice(0, MAX_CHARACTERS);
        problem = "The bundle is too large to show, so its end is missing.";
        reader.cancel().catch(() => {});
        break;
      }
    }
  } catch {
    problem = "The bundle is damaged. This is what could be read of it.";
  }
  // Only ever as text: nothing in a bundle may become a part of the page.
  output.textContent = text;
  note.textContent = problem;
}

const bundle = document.getElementById("bundle");
if (bundle) {
  const note = document.getElementById("note");
  show(bundle, note).catch(() => {
    note.textContent = "This browser cannot show the bundle.";
  });
}
