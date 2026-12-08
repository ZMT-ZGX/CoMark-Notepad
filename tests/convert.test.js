const test = require('node:test');
const assert = require('node:assert/strict');
const { Worker } = require('worker_threads');
const AdmZip = require('adm-zip');
const path = require('node:path');

const { spawnServer, stopServer } = require('./helpers');

const WORKER_PATH = path.join(__dirname, '..', 'convert-worker.js');

function runWorker(workerData, transferList) {
  return new Promise((resolve, reject) => {
    const worker = new Worker(WORKER_PATH, {
      workerData,
      ...(transferList ? { transferList } : {}),
    });
    worker.on('message', (msg) => {
      if (msg.ok) resolve(msg.markdown);
      else reject(new Error(msg.error));
    });
    worker.on('error', reject);
    worker.on('exit', (code) => {
      if (code !== 0) reject(new Error(`Worker exited with code ${code}`));
    });
  });
}

function createMinimalPptx() {
  const zip = new AdmZip();
  zip.addFile(
    '[Content_Types].xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
        '<Default Extension="xml" ContentType="application/xml"/>' +
        '<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>' +
        '<Override PartName="/ppt/slides/slide1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slide+xml"/>' +
        '</Types>'
    )
  );
  zip.addFile(
    '_rels/.rels',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>' +
        '</Relationships>'
    )
  );
  zip.addFile(
    'ppt/presentation.xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<p:presentation xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
        '<p:sldIdLst><p:sldId id="256" r:id="rId2"/></p:sldIdLst>' +
        '</p:presentation>'
    )
  );
  zip.addFile(
    'ppt/_rels/presentation.xml.rels',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
        '<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide1.xml"/>' +
        '</Relationships>'
    )
  );
  const slideXml = [
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
    '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">',
    '<p:cSld><p:spTree>',
    '<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr>',
    '<p:spPr/><p:txBody><a:p><a:r><a:t>Welcome Slide</a:t></a:r></a:p></p:txBody></p:sp>',
    '<p:graphicFrame><p:nvGraphicFramePr><p:cNvPr id="3" name="Table 1"/><p:nvPr/></p:nvGraphicFramePr>',
    '<p:graphic><p:graphicData><a:tbl>',
    '<a:tr><a:tc><a:txBody><a:p><a:r><a:t>Name</a:t></a:r></a:p></a:txBody></a:tc>',
    '<a:tc><a:txBody><a:p><a:r><a:t>Age</a:t></a:r></a:p></a:txBody></a:tc></a:tr>',
    '<a:tr><a:tc><a:txBody><a:p><a:r><a:t>Alice</a:t></a:r></a:p></a:txBody></a:tc>',
    '<a:tc><a:txBody><a:p><a:r><a:t>30</a:t></a:r></a:p></a:txBody></a:tc></a:tr>',
    '</a:tbl></p:graphicData></p:graphic></p:graphicFrame>',
    '<p:sp><p:nvSpPr><p:cNvPr id="4" name="Body 1"/><p:nvPr/></p:nvSpPr>',
    '<p:spPr/><p:txBody><a:p><a:r><a:t>Some body text here</a:t></a:r></a:p></p:txBody></p:sp>',
    '</p:spTree></p:cSld></p:sld>',
  ].join('');
  zip.addFile('ppt/slides/slide1.xml', Buffer.from(slideXml));
  return zip.toBuffer();
}

function createMinimalXlsx() {
  const zip = new AdmZip();
  zip.addFile(
    '[Content_Types].xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">' +
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>' +
        '<Default Extension="xml" ContentType="application/xml"/>' +
        '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>' +
        '<Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.worksheet+xml"/>' +
        '</Types>'
    )
  );
  zip.addFile(
    '_rels/.rels',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>' +
        '</Relationships>'
    )
  );
  zip.addFile(
    'xl/workbook.xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">' +
        '<sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets>' +
        '</workbook>'
    )
  );
  zip.addFile(
    'xl/_rels/workbook.xml.rels',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">' +
        '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>' +
        '</Relationships>'
    )
  );
  zip.addFile(
    'xl/worksheets/sheet1.xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
        '<sheetData>' +
        '<row r="1"><c r="A1" t="inlineStr"><is><t>ColA</t></is></c><c r="B1" t="inlineStr"><is><t>ColB</t></is></c></row>' +
        '<row r="2"><c r="A2" t="inlineStr"><is><t>ok</t></is></c><c r="B2"><v>42</v></c></row>' +
        '</sheetData>' +
        '</worksheet>'
    )
  );
  return zip.toBuffer();
}

test('MIME sniff: detects magic bytes, falls back to extension, and parses CSV', async () => {
  const jpegHeader = Buffer.from([
    0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0x00, 0x01, 0x00, 0x00, 0xff, 0xd9,
  ]);
  await assert.rejects(
    () =>
      runWorker({
        buffer: jpegHeader,
        ext: '.bin',
        mimeType: 'application/octet-stream',
        originalName: 'fake.bin',
      }),
    (err) => err.message !== 'UNSUPPORTED_FILE_TYPE'
  );

  await assert.rejects(
    () =>
      runWorker({
        buffer: Buffer.from('this is not a pdf at all'),
        ext: '.pdf',
        mimeType: 'application/pdf',
        originalName: 'not-a-pdf.pdf',
      }),
    (err) => err.message.length > 0
  );

  const md = await runWorker({
    buffer: Buffer.from('name,age\nAlice,30\nBob,25'),
    ext: '.csv',
    mimeType: 'text/csv',
    originalName: 'data.csv',
  });
  assert.match(md, /\| name \| age \|/);
  assert.match(md, /\| Alice \| 30 \|/);
});

test('CSV: strips BOM, handles blank rows cleanly, and rejects all-blank input', async () => {
  const bomMd = await runWorker({
    buffer: Buffer.from([0xef, 0xbb, 0xbf, ...Buffer.from('name,age\nAlice,30\n')]),
    ext: '.csv',
    mimeType: 'text/csv',
    originalName: 'export.csv',
  });
  assert.ok(!bomMd.includes('\uFEFF'), 'BOM must not survive into the markdown');
  assert.ok(bomMd.startsWith('| name | age |'), 'first header cell must be clean');
  assert.match(bomMd, /\| Alice \| 30 \|/);

  for (const input of ['\nname,age\nAlice,30\n', 'name,age\nAlice,30\n\n\n']) {
    assert.equal(
      await runWorker({ buffer: Buffer.from(input), ext: '.csv', mimeType: 'text/csv', originalName: 'data.csv' }),
      '| name | age |\n| --- | --- |\n| Alice | 30 |'
    );
  }

  const interior = await runWorker({
    buffer: Buffer.from('name,age\n\nAlice,30\n\nBob,40\n'),
    ext: '.csv',
    mimeType: 'text/csv',
    originalName: 'data.csv',
  });
  assert.equal(interior, '| name | age |\n| --- | --- |\n| Alice | 30 |\n|  |  |\n| Bob | 40 |');

  await assert.rejects(
    () =>
      runWorker({
        buffer: Buffer.from('\n\n\n'),
        ext: '.csv',
        mimeType: 'text/csv',
        originalName: 'data.csv',
      }),
    /Conversion returned empty result/
  );
});

test('CSV: MarkItDown parity (CR-only #2412, wide rows #2430, pipe escapes #2464)', async () => {
  assert.equal(
    await runWorker({
      buffer: Buffer.from('a,b\r1,2\r3,4'),
      ext: '.csv',
      mimeType: 'text/csv',
      originalName: 'cr-only.csv',
    }),
    '| a | b |\n| --- | --- |\n| 1 | 2 |\n| 3 | 4 |'
  );
  assert.equal(
    await runWorker({
      buffer: Buffer.from('a,b\n1,2,3,4\n'),
      ext: '.csv',
      mimeType: 'text/csv',
      originalName: 'wide.csv',
    }),
    '| a | b |  |  |\n| --- | --- | --- | --- |\n| 1 | 2 | 3 | 4 |'
  );
  assert.equal(
    await runWorker({
      buffer: Buffer.from('col\n"a\\|b"\n"a\\\\|b"\n'),
      ext: '.csv',
      mimeType: 'text/csv',
      originalName: 'pipes.csv',
    }),
    '| col |\n| --- |\n| a\\\\\\|b |\n| a\\\\\\\\\\|b |'
  );
});

test('unsupported type returns error', async () => {
  await assert.rejects(
    () =>
      runWorker({
        buffer: Buffer.from('binary data'),
        ext: '.exe',
        mimeType: 'application/x-msdownload',
        originalName: 'app.exe',
      }),
    /UNSUPPORTED_FILE_TYPE/
  );
});

test('HTML security: strips dangerous tags and blocks unsafe link/image protocols', async () => {
  const stripped = await runWorker({
    buffer: Buffer.from(
      '<p>safe paragraph</p><script>var evil = "xss"</script><style>body { background: red }</style>' +
        '<iframe src="evil.com"></iframe><noscript>enable js</noscript><p>also safe</p>'
    ),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'page.html',
  });
  assert.ok(stripped.includes('safe paragraph'));
  assert.ok(stripped.includes('also safe'));
  for (const bad of ['evil', 'var ', 'background', 'evil.com', 'enable js']) {
    assert.ok(!stripped.includes(bad), `Should strip: ${bad}`);
  }

  const linksMd = await runWorker({
    buffer: Buffer.from(
      '<a href="javascript:alert(1)">click me</a><a href="data:text/html,<h1>xss</h1>">data link</a>' +
        '<a href="vbscript:msgbox(1)">vb link</a><a href="https://example.com">safe link</a>'
    ),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'links.html',
  });
  assert.ok(!linksMd.includes('javascript:'));
  assert.ok(!linksMd.includes('data:text'));
  assert.ok(!linksMd.includes('vbscript:'));
  assert.ok(linksMd.includes('https://example.com'));
  assert.ok(linksMd.includes('safe link'));

  const imgMd = await runWorker({
    buffer: Buffer.from(
      '<img src="javascript:alert(1)" alt="bad img"><img src="data:image/png;base64,iVBOR" alt="data img">' +
        '<img src="https://example.com/photo.jpg" alt="good img">'
    ),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'images.html',
  });
  assert.ok(!imgMd.includes('javascript:'));
  assert.ok(!imgMd.includes('base64'));
  assert.ok(imgMd.includes('https://example.com/photo.jpg'));
});

test('HTML: converts checkboxes, normalizes whitespace, prefers data-src (#2417), keeps strikethrough (#2342)', async () => {
  const todoMd = await runWorker({
    buffer: Buffer.from('<ul><li><input type="checkbox" checked> Done</li><li><input type="checkbox"> Todo</li></ul>'),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'todo.html',
  });
  assert.ok(todoMd.includes('[x]'));
  assert.ok(todoMd.includes('[ ]'));

  const normMd = await runWorker({
    buffer: Buffer.from('<p>line1</p>\n\n\n\n\n<p>line2</p>'),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'normalize.html',
  });
  assert.ok(!normMd.includes('\n\n\n'));

  const lazyMd = await runWorker({
    buffer: Buffer.from(
      '<img src="data:image/gif;base64,R0lGODlhAQABAIAAAP///wAAACH5BAEAAAAALAAAAAABAAEAAAICRAEAOw==" data-src="https://example.com/real.png" alt="lazy">' +
        '<img src="data:image/gif;base64,R0lGOD==" data-src="javascript:alert(1)" alt="blocked">'
    ),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'lazy.html',
  });
  assert.ok(lazyMd.includes('![lazy](https://example.com/real.png)'));
  assert.ok(!lazyMd.includes('javascript:'));

  const strikeMd = await runWorker({
    buffer: Buffer.from('<p><strike>old</strike> and <span style="text-decoration: line-through">gone</span></p>'),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'strike.html',
  });
  assert.ok(strikeMd.includes('~~old~~'));
  assert.ok(strikeMd.includes('~~gone~~'));
});

test('PPTX: extracts title/table/body/notes, omits empty meta (#2442/#2427), rejects empty slides', async () => {
  const zip = new AdmZip(createMinimalPptx());
  zip.addFile(
    'ppt/notesSlides/notesSlide1.xml',
    Buffer.from(
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>' +
        '<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
        '<p:cSld><p:spTree><p:sp><p:nvSpPr><p:cNvPr id="2" name="Notes"/><p:nvPr/></p:nvSpPr>' +
        '<p:spPr/><p:txBody><a:p><a:r><a:t>Speaker notes content</a:t></a:r></a:p></p:txBody></p:sp>' +
        '</p:spTree></p:cSld></p:notes>'
    )
  );
  const md = await runWorker({
    buffer: zip.toBuffer(),
    ext: '.pptx',
    mimeType: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    originalName: 'notes.pptx',
  });
  assert.ok(md.includes('## Welcome Slide'));
  assert.match(md, /\| Name \| Age \|/);
  assert.match(md, /\| Alice \| 30 \|/);
  assert.ok(md.includes('Some body text here'));
  assert.ok(md.includes('Speaker notes content'));
  assert.ok(md.includes('**Notes:**'));

  const emptyMetaZip = new AdmZip();
  emptyMetaZip.addFile(
    'ppt/slides/slide1.xml',
    Buffer.from(
      '<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
        '<p:cSld><p:spTree>' +
        '<p:sp><p:nvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>   </a:t></a:r></a:p></p:txBody></p:sp>' +
        '<p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>Slide body</a:t></a:r></a:p></p:txBody></p:sp>' +
        '</p:spTree></p:cSld></p:sld>'
    )
  );
  emptyMetaZip.addFile(
    'ppt/notesSlides/notesSlide1.xml',
    Buffer.from(
      '<p:notes xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">' +
        '<p:cSld><p:spTree>' +
        '<p:sp><p:nvSpPr><p:nvPr><p:ph type="sldImg"/></p:nvPr></p:nvSpPr><p:txBody><a:p><a:r><a:t>Slide 1</a:t></a:r></a:p></p:txBody></p:sp>' +
        '<p:sp><p:nvSpPr><p:nvPr/></p:nvSpPr><p:txBody><a:p><a:r><a:t>1</a:t></a:r></a:p></p:txBody></p:sp>' +
        '</p:spTree></p:cSld></p:notes>'
    )
  );
  const metaMd = await runWorker({
    buffer: emptyMetaZip.toBuffer(),
    ext: '.pptx',
    mimeType: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
    originalName: 'empty-meta.pptx',
  });
  assert.ok(metaMd.includes('<!-- Slide 1 -->'));
  assert.ok(!metaMd.includes('## '));
  assert.ok(!metaMd.includes('Notes:'));

  const noSlides = new AdmZip();
  noSlides.addFile('not-a-pptx.txt', Buffer.from('hello'));
  await assert.rejects(
    () =>
      runWorker({
        buffer: noSlides.toBuffer(),
        ext: '.pptx',
        mimeType: 'application/vnd.openxmlformats-officedocument.presentationml.presentation',
        originalName: 'empty.pptx',
      }),
    /No slide content found/
  );
});

test('Worker transferList & PNG dimensions: zero-copy handoff and image metadata output', async () => {
  const payload = 'k,v\n' + 'x,1\n'.repeat(8000);
  const bytes = Buffer.byteLength(payload, 'utf8');
  const ab = new ArrayBuffer(bytes);
  const buf = Buffer.from(ab);
  buf.write(payload, 0, 'utf8');
  const csvMd = await runWorker(
    { buffer: buf, ext: '.csv', mimeType: 'text/csv', originalName: 'large.csv' },
    [ab]
  );
  assert.equal(ab.byteLength, 0, 'ArrayBuffer should be detached after zero-copy transfer');
  assert.ok(csvMd.startsWith('| k | v |'));

  const pngBuffer = Buffer.from(
    '89504e470d0a1a0a0000000d49484452000000010000000108020000009001' +
      '2e00000000c4944415408d763f8cf00000002000160e227cf0000000049454e44ae426082',
    'hex'
  );
  const pngMd = await runWorker({
    buffer: pngBuffer,
    ext: '.png',
    mimeType: 'image/png',
    originalName: 'test.png',
  });
  assert.ok(pngMd.includes('1 x 1'));
  assert.ok(pngMd.includes('png'));
});

test('XLSX: strips unindexed 2GB local header and rejects forged zero-compressed entry', async () => {
  const cleanBuf = createMinimalXlsx();
  const fakeName = Buffer.from('xl/worksheets/sheet_bomb.xml', 'utf8');
  const fakeData = Buffer.from('<bad/>', 'utf8');
  const fakeLfh = Buffer.alloc(30 + fakeName.length + fakeData.length);
  fakeLfh.writeUInt32LE(0x04034b50, 0);
  fakeLfh.writeUInt16LE(20, 4);
  fakeLfh.writeUInt32LE(fakeData.length, 18);
  fakeLfh.writeUInt32LE(0x7fffffff, 22);
  fakeLfh.writeUInt16LE(fakeName.length, 26);
  fakeName.copy(fakeLfh, 30);
  fakeData.copy(fakeLfh, 30 + fakeName.length);

  const combined = Buffer.concat([fakeLfh, cleanBuf]);
  const eocdOff = combined.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  assert.ok(eocdOff > 0);
  const cdOffset = combined.readUInt32LE(eocdOff + 16) + fakeLfh.length;
  combined.writeUInt32LE(cdOffset, eocdOff + 16);
  let ptr = cdOffset;
  const cdCount = combined.readUInt16LE(eocdOff + 10);
  for (let i = 0; i < cdCount; i++) {
    assert.equal(combined.readUInt32LE(ptr), 0x02014b50);
    combined.writeUInt32LE(combined.readUInt32LE(ptr + 42) + fakeLfh.length, ptr + 42);
    ptr +=
      46 +
      combined.readUInt16LE(ptr + 28) +
      combined.readUInt16LE(ptr + 30) +
      combined.readUInt16LE(ptr + 32);
  }

  const md = await runWorker({
    buffer: combined,
    ext: '.xlsx',
    mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
    originalName: 'polyglot.xlsx',
  });
  assert.match(md, /\| ColA \| ColB \|/);
  assert.match(md, /\| ok \| 42 \|/);

  const badBuf = Buffer.from(cleanBuf);
  const badEocd = badBuf.lastIndexOf(Buffer.from([0x50, 0x4b, 0x05, 0x06]));
  const badCd = badBuf.readUInt32LE(badEocd + 16);
  badBuf.writeUInt32LE(0, badCd + 20);
  badBuf.writeUInt32LE(1024, badCd + 24);
  await assert.rejects(
    () =>
      runWorker({
        buffer: badBuf,
        ext: '.xlsx',
        mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
        originalName: 'forged-cd.xlsx',
      }),
    (err) => err && /entry declares bytes with zero compressed length/.test(err.message)
  );
});

test('Worker hardening: rejects sparse XLSX coordinate bombs, blocks unsafe HTML links, fences triple backticks', async () => {
  const sparseZip = new AdmZip(createMinimalXlsx());
  sparseZip.updateFile(
    'xl/worksheets/sheet1.xml',
    Buffer.from(
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">' +
        '<dimension ref="A1:XFD1048576"/>' +
        '<sheetData><row r="1048576"><c r="XFD1048576" t="inlineStr"><is><t>boom</t></is></c></row></sheetData>' +
        '</worksheet>'
    )
  );
  await assert.rejects(
    () =>
      runWorker({
        buffer: sparseZip.toBuffer(),
        ext: '.xlsx',
        mimeType: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
        originalName: 'sparse-bomb.xlsx',
      }),
    (err) => err && /worksheet|dimension|coordinate|column|row/i.test(err.message)
  );

  const htmlMd = await runWorker({
    buffer: Buffer.from(
      '<p><a href="javascript:alert(1)">bad</a> <a href="https://example.com">ok</a></p>' +
        '<pre><code>```js\nconsole.log(1)\n```</code></pre>'
    ),
    ext: '.html',
    mimeType: 'text/html',
    originalName: 'hardened.html',
  });
  assert.ok(!htmlMd.includes('javascript:'));
  assert.ok(htmlMd.includes('https://example.com'));
  assert.ok(htmlMd.includes('````'));
});

test('capabilities API returns conversion info', async () => {
  const server = await spawnServer({}, { label: 'convert-cap' });
  try {
    const res = await fetch(`${server.baseUrl}/api/convert/capabilities`);
    assert.equal(res.status, 200);
    const data = await res.json();
    assert.ok(Array.isArray(data.extensions));
    assert.ok(data.extensions.includes('pdf'));
    assert.ok(data.extensions.includes('pptx'));
    assert.ok(data.extensions.includes('jpg'));
    assert.ok(typeof data.maxBytes === 'number');
    assert.ok(typeof data.features === 'object');
  } finally {
    await stopServer(server);
  }
});
