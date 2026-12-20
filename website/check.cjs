// Run the commands rendered by Rip against an isolated pair of local folders.
const assert = require('node:assert/strict')
const { execFileSync } = require('node:child_process')
const fs = require('node:fs')
const http = require('node:http')
const os = require('node:os')
const path = require('node:path')
const puppeteer = require('puppeteer-core')

const root = path.resolve(__dirname, '..')
const binary = './target/release/whisk'

function checkMirror(commands) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'whisk-site-'))
  try {
    const run = command => {
      const [exe, ...args] = command.split(' ')
      assert.equal(exe, binary)
      return execFileSync(path.resolve(root, exe), args, { cwd, encoding: 'utf8' })
    }
    assert.match(run(`${binary} --help`), /mirror/)
    fs.mkdirSync(`${cwd}/photos`)
    fs.mkdirSync(`${cwd}/backup/photos`, { recursive: true })
    for (const [file, bytes] of Object.entries({
      'photos/coast.jpg': 'add',
      'photos/forest.jpg': 'new',
      'backup/photos/forest.jpg': 'old',
      'backup/photos/sunset.jpg': 'extra',
    })) {
      fs.writeFileSync(`${cwd}/${file}`, bytes)
      fs.utimesSync(`${cwd}/${file}`, 1700000000, 1700000000)
    }
    const [compare, preview, apply, verify] = commands
    const differences = run(compare)
    assert.match(differences, /XXH3-128/)
    assert.match(differences, /update\s+"forest\.jpg"/)
    const plan = run(preview)
    assert.deepEqual(plan.match(/^\w+\s+"[^"]+"/gm).map(row => row.split(/\s+/)), [
      ['add', '"coast.jpg"'], ['update', '"forest.jpg"'], ['delete', '"sunset.jpg"'],
    ])
    const id = plan.match(/--apply ([a-f0-9]{32})\b/)?.[1]
    assert.ok(id, plan)
    assert.equal(fs.readFileSync(`${cwd}/backup/photos/forest.jpg`, 'utf8'), 'old')
    assert.equal(fs.readFileSync(`${cwd}/backup/photos/sunset.jpg`, 'utf8'), 'extra')
    assert.equal(fs.existsSync(`${cwd}/backup/photos/coast.jpg`), false)
    run(apply.replace(' ID ', ` ${id} `))
    assert.deepEqual(fs.readdirSync(`${cwd}/backup/photos`).sort(), ['coast.jpg', 'forest.jpg'])
    for (const name of ['coast.jpg', 'forest.jpg']) {
      assert.deepEqual(fs.readFileSync(`${cwd}/backup/photos/${name}`), fs.readFileSync(`${cwd}/photos/${name}`))
    }
    assert.match(run(verify), /XXH3-128/)
  } finally {
    fs.rmSync(cwd, { recursive: true, force: true })
  }
}

async function check() {
  const browser = await puppeteer.launch({ executablePath: process.env.CHROME, headless: true })
  const server = http.createServer((req, res) => {
    const file = req.url === '/whisk/' ? 'index.html' : req.url.slice('/whisk/'.length)
    if (!/^(index\.html|(site|assets)\/[\w.-]+)$/.test(file)) return res.writeHead(404).end()
    const mime = { '.js': 'text/javascript', '.css': 'text/css', '.html': 'text/html', '.svg': 'image/svg+xml' }
    res.setHeader('Content-Type', mime[path.extname(file)] || 'application/octet-stream')
    fs.createReadStream(path.join(root, 'docs', file)).on('error', () => res.writeHead(404).end()).pipe(res)
  })
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    const page = await browser.newPage()
    const errors = []
    page.on('pageerror', error => errors.push(error.message))
    await page.evaluateOnNewDocument(() => {
      Object.defineProperty(navigator, 'clipboard', {
        value: { writeText: async text => { window.copied = text } },
      })
    })
    await page.goto(`http://127.0.0.1:${server.address().port}/whisk/#sync`, { waitUntil: 'networkidle0' })
    assert.deepEqual(errors, [])
    const modes = '.terminal .modes button'
    await page.click(`${modes}:last-child`)
    await page.click('.terminal .copy')
    const status = () => page.$eval('.terminal [role=status]', el => el.textContent)
    assert.equal(await status(), 'Copied')
    await page.click(`${modes}:first-child`)
    assert.equal(await page.evaluate(() => window.copied), 'whisk photos vacation')
    assert.equal(await status(), '')
    await page.click(`${modes}:last-child`)
    assert.equal(await status(), '')

    assert.equal(await page.$('.workflow li:nth-child(3) .copy'), null)
    for (const flag of ['', ' --checksum']) {
      const toggle = '.workflow .filter'
      if (await page.$eval(toggle, el => el.ariaPressed === 'true') !== Boolean(flag)) await page.click(toggle)
      const commands = await page.$$eval('.workflow .command code', els => els.map(el => el.textContent))
      assert.deepEqual(commands, [
        `compare${flag}`, `mirror${flag} --dry-run`, `mirror${flag} --apply ID`, 'verify',
      ].map(args => `${binary} ${args} photos backup/photos`))
      if (flag) checkMirror(commands)
    }
    for (const width of [320, 390, 768, 960, 1280]) {
      await page.setViewport({ width, height: 900 })
      assert.ok(await page.evaluate(() => document.body.scrollWidth <= innerWidth), `overflow at ${width}px`)
    }
    assert.deepEqual(errors, [])
    console.log('Clipboard, command templates, reviewed mirror, verification, and layout passed.')
  } finally {
    server.close()
    await browser.close()
  }
}

check().catch(error => { console.error(error); process.exitCode = 1 })
