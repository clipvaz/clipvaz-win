export const asset = (path: string): string => {
  const base = import.meta.env.BASE_URL.replace(/\/$/, '');
  return `${base}${path.startsWith('/') ? path : `/${path}`}`;
};

export const RELEASE = {
  version: 'v0.1.3',
  siteUrl: 'https://clipvaz.github.io/clipvaz-win/',
  msiUrl: 'https://github.com/clipvaz/clipvaz-win/releases/download/v0.1.3/clipvaz-0.1.3-windows-x64.msi',
  zipUrl: 'https://github.com/clipvaz/clipvaz-win/releases/download/v0.1.3/clipvaz-0.1.3-windows-x64-portable.zip',
  sumsUrl: 'https://github.com/clipvaz/clipvaz-win/releases/download/v0.1.3/SHA256SUMS.txt',
  releaseUrl: 'https://github.com/clipvaz/clipvaz-win/releases/tag/v0.1.3',
  repoUrl: 'https://github.com/clipvaz/clipvaz-win',
  featuresUrl: 'https://github.com/clipvaz/clipvaz-win/blob/main/FEATURES.md',
  securityUrl: 'https://github.com/clipvaz/clipvaz-win/blob/main/SECURITY.md',
} as const;

export interface PreviewSlide {
  id: string;
  label: string;
  title: string;
  description: string;
  actions: string[];
  image: string;
  width: number;
  height: number;
  alt: string;
  caption: string;
}

export const PREVIEW_SLIDES: PreviewSlide[] = [
  {
    id: 'screenshots',
    label: 'Screenshots',
    title: 'Fix screenshots before pasting into chat',
    description:
      'Auto-trim blank borders, blur phone numbers, extract text (OCR), or shrink to WebP right in preview.',
    actions: ['Auto-trim', 'Blur / Redact', 'Extract Text', 'WebP'],
    image: '/captures/02-preview-screenshot.webp',
    width: 1424,
    height: 673,
    alt: 'Clipvaz showing a captured invoice screenshot beside the Smart Preview panel with Extract Text, Blur, and Enter paste actions.',
    caption: 'Screenshot preview with blur, OCR, trim, and WebP tools',
  },
  {
    id: 'pdfs',
    label: 'PDFs',
    title: 'Shrink, merge, or pull text from PDFs locally',
    description:
      'Shrink heavy PDFs for WhatsApp, merge or rotate pages, strip metadata, or extract text without uploading online.',
    actions: ['WA Small', 'Balanced', 'Merge PDFs', 'Extract Text'],
    image: '/captures/06-preview-pdf.webp',
    width: 1278,
    height: 1245,
    alt: 'Clipvaz showing a copied Q4 proposal PDF document with crisp HiDPI local preview.',
    caption: 'Local HiDPI PDF preview with WA Small compression',
  },
  {
    id: 'links',
    label: 'Links',
    title: 'Inspect any link and drop tracking junk',
    description:
      'See the page card safely, toggle query parameters, strip utm/fbclid tags, or generate a QR code in one click.',
    actions: ['Copy Clean', 'Toggle Params', 'Safety Check', 'Make QR'],
    image: '/captures/04-preview-link.webp',
    width: 1274,
    height: 822,
    alt: 'Clipvaz displaying a GitHub link preview card with banner, query parameter checkboxes, and Copy Clean button.',
    caption: 'Safe link preview and one-click tracker removal',
  },
  {
    id: 'translation',
    label: 'Text, Edit & Cleaner',
    title: 'Edit in place, clean text, or translate offline',
    description:
      'Re-edit any clip inline with Find & Replace, grab phones or prices as Smart Chips, or translate across 11 languages offline.',
    actions: ['Edit In-Place', 'Find & Replace', 'Smart Chips', '11 Languages'],
    image: '/captures/05-preview-text.webp',
    width: 1274,
    height: 603,
    alt: 'Clipvaz showing everyday text with detected unit and tax quick chips in the preview panel.',
    caption: 'Inline edit, Smart Grab Chips, and text cleanup',
  },
  {
    id: 'units',
    label: 'Calculator, Tax & Units',
    title: 'Calculate tax, sum prices, or convert 19 unit types',
    description:
      'Type = for math, PPN tax splits, messy price sums, currency rates, and 19 unit categories — hit Enter to paste.',
    actions: ['= 175 cm', '= 36.5 c', 'Tax & Sums', 'Batch Convert'],
    image: '/captures/09-calculator.webp',
    width: 553,
    height: 603,
    alt: 'Clipvaz search bar converting = 175 cm instantly to 68.9 in and 5 ft 8.9 in.',
    caption: 'Instant math, tax, and 19-category unit converter',
  },
  {
    id: 'colors',
    label: 'Colors',
    title: 'Check WCAG contrast and grab any color format',
    description:
      'Sample any pixel with /pick, generate color harmonies and shades, check contrast, and copy HEX, OKLCH, or Tailwind.',
    actions: ['Contrast Compare', 'Tailwind Match', 'Harmonies', '/pick Loupe'],
    image: '/captures/03-preview-color.webp',
    width: 1274,
    height: 848,
    alt: 'Clipvaz Color Preview displaying #10B981 with HEX, RGB, HSL, OKLCH, Tailwind emerald-500, harmonies, and WCAG Contrast Compare.',
    caption: 'Color studio with harmonies, shades, and WCAG contrast',
  },
  {
    id: 'audio',
    label: 'Audio',
    title: 'Play voice memos and trim WAV clips inline',
    description:
      'Play and scrub recordings, trim or split WAV files, or strip ID3 tags without opening a media player.',
    actions: ['Inline Play', 'Trim / Split WAV', 'Strip Tags'],
    image: '/captures/07-preview-audio.webp',
    width: 1274,
    height: 603,
    alt: 'Clipvaz inline audio player previewing voice_memo_standup.wav with Play and scrub bar.',
    caption: 'Compact inline audio player and WAV tools',
  },
  {
    id: 'video',
    label: 'Video',
    title: 'Watch video clips and convert in one click',
    description:
      'Play MP4, WebM, and GIF clips right in preview, plus 720p shrink, mute, audio extract, or GIF presets via FFmpeg.',
    actions: ['Inline Player', '720p Shrink', 'Extract Audio', 'Make GIF'],
    image: '/captures/08-preview-video.webp',
    width: 1274,
    height: 603,
    alt: 'Clipvaz inline video player previewing ui_motion_preview.mp4 with Play overlay.',
    caption: 'Inline video player with optional one-click FFmpeg presets',
  },
];

export const ROLE_USE_CASES = [
  {
    id: 'designers',
    role: 'Designers & Creators',
    subtitle: 'Colors, harmonies & assets',
    points: [
      'Pick any screen color (/pick) & generate color harmonies + shades',
      'Check WCAG contrast & grab HEX, OKLCH, or Tailwind names',
      'Auto-trim blank edges and shrink PNGs to WebP',
      'Preview fonts, image palettes, and 3D models inline',
    ],
  },
  {
    id: 'developers',
    role: 'Developers & Engineers',
    subtitle: 'Code, APIs & safe terminal paste',
    points: [
      'Generate TS, Rust, Go & Python types from JSON or format SQL',
      'Inspect JWT expiry, Cron schedules, DSN & live Regex inline',
      'Convert cURL to fetch/axios/reqwest & copy clean git diffs',
      'Safe 1-line terminal paste (Shift+Enter) & multi-hash verify',
    ],
  },
  {
    id: 'office',
    role: 'Office, Admin & Finance',
    subtitle: 'PDFs, tax & long forms',
    points: [
      'Shrink & merge PDFs locally for WhatsApp or email',
      'Sum messy price lists, calculate tax (PPN) & swap 1.250,50',
      'Fill long web forms in order with 20-item Paste Queue',
      'Keep Work, Client, and Personal separate in 5 Workspaces',
    ],
  },
  {
    id: 'support',
    role: 'Support & Remote Teams',
    subtitle: 'Fast replies & screen sharing',
    points: [
      'Reuse reply Templates with {{name}} and {{date}} blanks',
      'Re-edit past clips in place before sending again',
      'Auto-blur history when Zoom, Teams, or recording opens',
      'Blur phone numbers on screenshots in 2 seconds',
    ],
  },
  {
    id: 'students',
    role: 'Students & Writers',
    subtitle: 'Reading, notes & languages',
    points: [
      'Unwrap broken line breaks copied from PDF papers',
      'Extract text directly out of lecture slides (OCR)',
      'Translate across 11 languages offline on your PC',
      'Collect rough snippets inside a floating /note scratchpad',
    ],
  },
  {
    id: 'everyday',
    role: 'Everyday Windows Users',
    subtitle: 'Daily shortcuts & phone QR',
    points: [
      'Send or receive files & text with your phone via Wi-Fi QR',
      'Convert 19 unit types (cm/in, °C/°F, kg/lb, currency)',
      'Strip ?utm tracking junk & generate QR codes in 1 click',
      'Keep unlimited history searchable even after restarts',
    ],
  },
] as const;

export const WORKFLOW_SPOTLIGHTS = [
  {
    id: 'sessions',
    title: 'Group copies by project so nothing gets buried',
    benefit:
      'Save related links, screenshots, and notes as a named Session and pick up right where you left off — even after restarts.',
    highlights: [
      'Save a set of related clips in one click',
      'Pin go-to sessions and resume your last viewed clip',
    ],
    image: '/captures/11-sessions.webp',
    alt: 'Clipvaz Sessions tab showing saved sessions Q4 Client Handover and Brand Palette & Links.',
  },
  {
    id: 'templates',
    title: 'Stop retyping the same replies and messages',
    benefit:
      'Create reusable replies with {{name}}, {{date}}, or {{clip}} blanks and inline @ autocomplete before pasting.',
    highlights: [
      'Auto-fill date, time, clipboard, or choice chips',
      'Scope templates to specific apps or workspaces',
    ],
    image: '/captures/12-templates.webp',
    alt: 'Clipvaz Templates tab listing Meeting Follow-Up, Invoice Confirmation, and Quick Clipboard Reply.',
  },
  {
    id: 'commands',
    title: 'Run screen tools & phone QR transfer from your keyboard',
    benefit:
      'Type / to snip your screen, grab text (OCR), sample a color, or exchange files with your phone over local Wi-Fi QR.',
    highlights: [
      '/receive — send or receive phone files & text over local Wi-Fi',
      '/snip, /ocr, /pick, and /note scratchpad in one keystroke',
    ],
    image: '/captures/10-commands.webp',
    alt: 'Clipvaz Command Bar opened with / showing instant built-in tools including /receive QR.',
  },
] as const;

export const CASE_STUDIES = [
  {
    id: 'blur',
    task: 'Hide a phone number on a screenshot',
    beforeCount: 5,
    afterCount: 2,
    beforeSteps: ['Screenshot', 'Open Paint', 'Draw blur', 'Save file', 'Upload to chat'],
    afterSteps: ['Blur in preview', 'Paste'],
    saved: '5 → 2 steps · 0 leftover files',
    highlight: 'No Paint. No Desktop clutter.',
  },
  {
    id: 'pdf',
    task: 'Make a PDF small enough for WhatsApp',
    beforeCount: 5,
    afterCount: 2,
    beforeSteps: ['Open browser', 'Find PDF site', 'Upload file', 'Wait & download', 'Attach'],
    afterSteps: ['Click WA Small', 'Paste'],
    saved: '5 → 2 steps · 0 uploads',
    highlight: 'Private file never leaves your PC.',
  },
  {
    id: 'link',
    task: 'Share a clean link or move a file from phone',
    beforeCount: 4,
    afterCount: 1,
    beforeSteps: ['Send to self on chat', 'Wait for upload', 'Download on PC', 'Clean link manually'],
    afterSteps: ['Scan Wi-Fi QR / Copy Clean'],
    saved: '4 → 1 step · stays on local Wi-Fi',
    highlight: 'Direct phone ↔ PC QR & clean links.',
  },
  {
    id: 'convert',
    task: 'Sum prices, calculate tax, or convert units',
    beforeCount: 4,
    afterCount: 1,
    beforeSteps: ['Copy numbers', 'Open calculator / tab', 'Retype tax or unit', 'Copy answer back'],
    afterSteps: ['Type = or click Smart Chip → Enter'],
    saved: '4 → 1 flow · 0 new tabs',
    highlight: 'Tax (PPN), dirty sums & 19 unit types.',
  },
] as const;

export const FEATURE_GROUPS = [
  {
    id: 'paste',
    label: 'Find, Edit & Paste',
    summary: 'Fast daily pasting with in-place re-editing and Smart Grab Chips.',
    image: '/captures/01-main-list.webp',
    secondaryImage: '/captures/05-preview-text.webp',
    secondaryKind: 'desktop' as const,
    imageAlt: 'Clipvaz main clipboard history list on Windows 11.',
    secondaryAlt: 'Clipvaz smart chips and inline text editing preview.',
    imageCaption: 'Instant search, unlimited history & in-place re-editing',
    items: [
      'Edit any copied clip directly in place + inline Find & Replace with Undo',
      'Smart Grab Chips extract links, emails, phones, units & prices automatically',
      'Instant search across unlimited history and text inside screenshots',
      'Filter by app, date, or type — empty filter chips stay hidden',
      'Always-on-top Mini Mode (M) & tear-off floating sticky windows',
      'Pin favorites (P), add custom card titles, and sort by most used',
    ],
  },
  {
    id: 'media',
    label: 'Images, QR & Media',
    summary: 'Quick fixes for screenshots, colors, QR codes, audio, and video.',
    image: '/captures/02-preview-screenshot.webp',
    secondaryImage: '/captures/08-preview-video.webp',
    secondaryKind: 'desktop' as const,
    imageAlt: 'Clipvaz screenshot preview with Blur, Trim, Extract Text, and WebP tools.',
    secondaryAlt: 'Clipvaz inline video player previewing ui_motion_preview.mp4.',
    imageCaption: 'Blur, trim, OCR, color harmonies, QR & inline audio/video',
    items: [
      'Region screenshot (/snip), text extractor (/ocr), and color picker (/pick)',
      'Auto-trim blank borders with before/after preview and blur private areas',
      'Stitch 2+ screenshots, shrink to WebP, convert PNG/JPG/ICO, or pack to PDF',
      'Generate single/multi-link QR codes and decode QR codes from screenshots',
      'Play & scrub audio/video clips and watch animated GIFs right in preview',
      'Extract image palettes, generate color harmonies & preview fonts/3D files',
    ],
  },
  {
    id: 'cleaner',
    label: 'Text Cleaner, Tax & Units',
    summary: 'Clean messy copy, calculate finance & tax, and convert units offline.',
    image: '/captures/05-preview-text.webp',
    secondaryImage: '/captures/09-calculator.webp',
    secondaryKind: 'desktop' as const,
    imageAlt: 'Clipvaz text preview with detected unit and tax quick chips.',
    secondaryAlt: 'Clipvaz instant search bar converting = 175 cm to inches and feet.',
    imageCaption: '19 unit categories, PPN/tax, dirty price sums & text cleanup',
    items: [
      'Text cleaner: unwrap broken PDF lines, strip invisible chars & chat noise',
      'PII anonymizer redacts emails, phones, IPs & tokens before sharing',
      'Finance engine: add/split tax (PPN), sum messy price lists, Terbilang & stats',
      'Flip US ↔ ID decimals (1.250,50 ↔ 1,250.50) and offline-cached FX rates',
      'Convert 19 unit categories & batch-convert all units inside a paragraph',
      'Turn phone numbers into WhatsApp links (wa.me) and tidy CC email lists',
    ],
  },
  {
    id: 'files',
    label: 'PDF, Files & Translate',
    summary: 'Handle documents and languages locally without uploading files online.',
    image: '/captures/14-pdf-file-tools.webp',
    secondaryImage: '/captures/06-preview-pdf.webp',
    secondaryKind: 'desktop' as const,
    imageAlt: 'Clipvaz Fluent 2 context menu on Q4_Design_Proposal.pdf showing Compress PDF, Check File Hash, and Send to Phone.',
    secondaryAlt: 'Clipvaz previewing Q4 Design Proposal PDF locally on Windows 11.',
    imageCaption: '100% local PDF compression, file tools & 11-language offline translation',
    items: [
      'Shrink PDFs (Balanced or WA Small), merge, rotate, strip details, or pull text',
      'Trim or split WAV audio files and strip embedded ID3 tags',
      'Optional video presets (MP4, mute, 720p, extract audio, GIF) with 1-click FFmpeg',
      'Convert tables & data between CSV, TSV, JSON, YAML, TOML, and SRT/VTT',
      'Optional offline translation across 11 languages (EN, ID, JA, ZH, KO, ES, FR, DE, AR, JV, SU)',
      'Optional add-ons exit automatically when idle so they use 0 MB memory',
    ],
  },
  {
    id: 'workflows',
    label: 'Sessions, Sharing & Spaces',
    summary: 'Organize projects, pair with your phone over Wi-Fi QR, and stay safe on calls.',
    image: '/captures/15-lan-qr-receive.webp',
    secondaryImage: '/captures/16-mobile-qr-ui.webp',
    secondaryKind: 'phone' as const,
    imageAlt: 'Clipvaz PC Receive from Phone QR screen with 5-minute countdown.',
    secondaryAlt: 'Clipvaz Mobile Web UI opened on a phone to send text or files straight to PC over local Wi-Fi.',
    imageCaption: 'PC QR screen paired live with the Mobile Web UI over local Wi-Fi',
    items: [
      'Phone ↔ PC Wi-Fi QR Share (/receive & send) for text and files on local LAN',
      'Named Clipboard Sessions to save and resume project groups after restarts',
      'Reusable Templates with {{date}}, {{time}}, {{clip}}, choices, and @ menu',
      'Step-by-step Paste Queue (Q, up to 20 items) for filling long web forms safely',
      'Multi-Workspace support (up to 5 Workspaces: Personal, Work, Client & more)',
      'Configurable auto-blur during calls/recording + AES-256-GCM encrypted backups',
    ],
  },
] as const;

export interface CompareRow {
  feature: string;
  winv: { label: string; kind: 'no' | 'partial' | 'yes' };
  ditto: { label: string; kind: 'no' | 'partial' | 'yes' };
  rememory: { label: string; kind: 'no' | 'partial' | 'yes' };
  copyq: { label: string; kind: 'no' | 'partial' | 'yes' };
  clipvaz: string;
}

export const RAM_BENCHMARKS = [
  {
    name: 'Clipvaz',
    stack: 'Built directly for Windows 11',
    ramLabel: '~3 MB idle',
    note: '142 built-in smart tools · instant search across 10,000+ copies',
    pct: 9,
    isClipvaz: true,
  },
  {
    name: 'Ditto',
    stack: 'Classic lightweight Windows utility',
    ramLabel: '~2–8 MB idle',
    note: 'Very light with an older classic look · no built-in smart tools',
    pct: 14,
    isClipvaz: false,
  },
  {
    name: 'CopyQ',
    stack: 'Cross-platform desktop app',
    ramLabel: '~30–80 MB idle',
    note: 'Heavier desktop toolkit · needs manual scripts for extra tools',
    pct: 68,
    isClipvaz: false,
  },
  {
    name: 'Rememory',
    stack: 'Modern Windows 11 app',
    ramLabel: '~40–90+ MB idle',
    note: 'Clean Windows 11 look · uses noticeably more background memory',
    pct: 88,
    isClipvaz: false,
  },
] as const;

export const COMPARISON_ROWS: CompareRow[] = [
  {
    feature: 'Built-in Smart Tools',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'None', kind: 'no' },
    rememory: { label: 'None', kind: 'no' },
    copyq: { label: 'Manual scripts', kind: 'partial' },
    clipvaz: '142 contextual tools (blur, PDF, OCR, QR)',
  },
  {
    feature: 'In-Place Re-Edit & Find/Replace',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'Basic text', kind: 'partial' },
    rememory: { label: 'Basic text', kind: 'partial' },
    copyq: { label: 'Basic / external', kind: 'partial' },
    clipvaz: 'Inline edit + Find & Replace + Undo',
  },
  {
    feature: 'Smart Chips, Text Cleaner & Tax',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'Plain text', kind: 'partial' },
    rememory: { label: 'Link only', kind: 'partial' },
    copyq: { label: 'Scripts', kind: 'partial' },
    clipvaz: 'Phones, links, PII redact, tax (PPN) & FX',
  },
  {
    feature: 'Phone ↔ PC Wi-Fi QR Share',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'None', kind: 'no' },
    rememory: { label: 'None', kind: 'no' },
    copyq: { label: 'None', kind: 'no' },
    clipvaz: 'Local LAN file & text QR + multi-QR',
  },
  {
    feature: 'Rich Media & File Preview',
    winv: { label: 'Plain only', kind: 'no' },
    ditto: { label: 'Text & image', kind: 'partial' },
    rememory: { label: 'Text, image, link', kind: 'partial' },
    copyq: { label: 'Text & image', kind: 'partial' },
    clipvaz: 'Image, PDF, Audio, Video, Color, Font & 3D',
  },
  {
    feature: 'Unit Converter & Calculator (=)',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'None', kind: 'no' },
    rememory: { label: 'None', kind: 'no' },
    copyq: { label: 'None', kind: 'no' },
    clipvaz: '19 categories + batch paragraph convert',
  },
  {
    feature: 'Offline Translator',
    winv: { label: 'None', kind: 'no' },
    ditto: { label: 'None', kind: 'no' },
    rememory: { label: 'None', kind: 'no' },
    copyq: { label: 'None', kind: 'no' },
    clipvaz: '11 languages offline (0 MB idle)',
  },
  {
    feature: 'Dynamic Templates & Paste Queue',
    winv: { label: 'Pin only', kind: 'no' },
    ditto: { label: 'Static clips', kind: 'partial' },
    rememory: { label: 'Tags', kind: 'partial' },
    copyq: { label: 'Scripts', kind: 'partial' },
    clipvaz: '@ Variables + Sessions + 20-item Queue',
  },
  {
    feature: 'History Depth & Workspaces',
    winv: { label: '25 items max', kind: 'no' },
    ditto: { label: 'Unlimited', kind: 'yes' },
    rememory: { label: 'Unlimited', kind: 'yes' },
    copyq: { label: 'Configurable', kind: 'yes' },
    clipvaz: 'Unlimited (0 = forever) + 5 Workspaces',
  },
  {
    feature: 'Shortcut, Encryption & Auto-Blur',
    winv: { label: 'Fixed Win+V', kind: 'partial' },
    ditto: { label: 'Custom hotkey', kind: 'partial' },
    rememory: { label: 'Custom / Win+V', kind: 'partial' },
    copyq: { label: 'Tab encrypt', kind: 'partial' },
    clipvaz: 'Custom/Win+V · AES-256-GCM · Call Auto-Blur',
  },
];

export const FAQS = [
  {
    q: 'Is this a clipboard manager, or a screenshot and PDF app?',
    a: 'A Windows 11 clipboard manager first. Tools like blur, PDF shrinking, translation, and unit conversion stay hidden until you open an item that can actually use them.',
  },
  {
    q: 'Will it replace or break my usual Win+V shortcut?',
    a: 'No. Clipvaz opens with Ctrl+Shift+V by default so Win+V stays untouched. You can switch to Win+V or any custom shortcut in Settings and revert anytime.',
  },
  {
    q: 'How do encryption and auto-blur during recording work?',
    a: 'Saved images use DPAPI + AES-256-GCM encryption and backups use Argon2id + AES-256-GCM. In Settings you can enable auto-blur when call or recording apps run, hide Clipvaz from capture, or press B anytime.',
  },
  {
    q: 'Will this slow down my laptop or drain battery?',
    a: 'No. Both core apps total 10.8 MB with no hidden browser behind them. Idle background memory stays around ~3 MB without optional add-ons, and optional tools stay at 0 MB until clicked.',
  },
  {
    q: 'Why does Windows show a warning when I open the installer?',
    a: 'Version v0.1.3 does not have a paid Microsoft signing certificate yet. The full source code is public under AGPL v3 and built by GitHub Actions with verifiable SHA-256 checksums.',
  },
  {
    q: 'What happens if I decide to uninstall?',
    a: 'Uninstall it like any normal Windows app. Your local history stays intact unless you delete it, and the included uninstall-restore.ps1 script restores Win+V cleanly if enabled.',
  },
] as const;
