ObjC.import('AppKit');
ObjC.import('Foundation');
function run(argv) {
  const size = 64;
  const fm = $.NSFileManager.defaultManager;
  const ws = $.NSWorkspace.sharedWorkspace;
  const out = [];
  const seen = {};
  function scan(dir, depth) {
    const items = fm.contentsOfDirectoryAtPathError($(dir), null);
    if (!items || items.isNil()) return;
    const n = items.count;
    for (let i = 0; i < n; i++) {
      const name = ObjC.unwrap(items.objectAtIndex(i));
      if (name.startsWith('.')) continue;
      const path = dir + '/' + name;
      if (name.endsWith('.app')) { add(path); }
      else if (depth > 0) {
        const isDir = Ref();
        if (fm.fileExistsAtPathIsDirectory($(path), isDir) && isDir[0]) scan(path, depth - 1);
      }
    }
  }
  function add(path) {
    const bundle = $.NSBundle.bundleWithPath($(path));
    if (!bundle || bundle.isNil()) return;
    const id = bundle.bundleIdentifier;
    if (!id || id.isNil()) return;
    const bid = ObjC.unwrap(id);
    if (seen[bid]) return;
    seen[bid] = true;
    const info = bundle.infoDictionary;
    let display = ObjC.unwrap(info.objectForKey('CFBundleDisplayName')) || ObjC.unwrap(info.objectForKey('CFBundleName'));
    if (!display) display = ObjC.unwrap(fm.displayNameAtPath($(path))).replace(/\.app$/, '');
    // Hide background-only helpers.
    const bg = ObjC.unwrap(info.objectForKey('LSBackgroundOnly'));
    const ui = ObjC.unwrap(info.objectForKey('LSUIElement'));
    if (bg === true || bg === 1 || bg === '1' || ui === true || ui === 1 || ui === '1') return;
    const img = ws.iconForFile($(path));
    let png = '';
    if (img && !img.isNil()) {
      // Draw into a bitmap of exactly size x size pixels. lockFocus would follow the display's backing scale (128 px on a
      // Retina Mac), which made engine.apps four times bigger than it needs to be.
      const rep = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
        null, size, size, 8, 4, true, false, $.NSDeviceRGBColorSpace, 0, 0);
      rep.setSize($.NSMakeSize(size, size));
      $.NSGraphicsContext.saveGraphicsState;
      $.NSGraphicsContext.setCurrentContext($.NSGraphicsContext.graphicsContextWithBitmapImageRep(rep));
      // A zero source rect draws the whole image; 2 is NSCompositingOperationSourceOver.
      img.drawInRectFromRectOperationFraction($.NSMakeRect(0, 0, size, size), $.NSMakeRect(0, 0, 0, 0), 2, 1);
      $.NSGraphicsContext.restoreGraphicsState;
      const data = rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $());
      if (data && !data.isNil()) png = ObjC.unwrap(data.base64EncodedStringWithOptions(0));
    }
    out.push({name: display, bundleId: bid, path: path, iconPngBase64: png});
  }
  for (const root of argv) scan(root, 1);
  out.sort((a, b) => a.name.toLowerCase() < b.name.toLowerCase() ? -1 : 1);
  return JSON.stringify(out);
}
