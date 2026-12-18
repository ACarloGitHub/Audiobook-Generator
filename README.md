<h1 align="center">
  <img src="assets/icon.jpg" alt="" width="80" style="vertical-align: middle; border-radius: 16px;">
  &nbsp;Audiobook Generator
</h1>

<p align="center">
  <strong>Your books, narrated by AI — locally, privately, beautifully</strong>
</p>

<p align="center">
  <strong>Status: active development - v0.9.0</strong> - Qwen3-TTS, OuteTTS, VoxCPM2, Audio8-TTS and ZONOS3-Mini working end-to-end on Windows; macOS and Linux build the same engines from the official sources. See the <a href="https://github.com/ACarloGitHub/Audiobook-Generator/releases">Releases</a> page for the changelog.
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-yellow?style=for-the-badge" alt="License"></a>
  <a href="https://www.patreon.com/c/PatataLab"><img src="https://img.shields.io/badge/Patreon-Support-FF424D?style=for-the-badge&logo=patreon&logoColor=white" alt="Patreon"></a>
  <a href="https://buymeacoffee.com/patatalab"><img src="https://img.shields.io/badge/Buy%20Me%20a%20Coffee-%23FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black" alt="Buy Me A Coffee"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey" alt="Platform">
  <img src="https://img.shields.io/badge/Hardware-GPU%20Required-green?logo=nvidia&logoColor=green" alt="GPU required">
  <img src="https://img.shields.io/badge/Privacy-Local%20Only-red?logo=privacy-essentials" alt="Privacy">
  <img src="https://img.shields.io/badge/Python-Not%20Required-success" alt="No Python required">
</p>

---

## Why Audiobook Generator?

- **Any time, anywhere** — Turn commute, gym, or morning run into reading time
- **Accessibility** — For those with visual impairments, a narrating voice makes books accessible again
- **Focus mode** — Struggling to read? Let a voice guide you through the story
- **Free forever** — No subscriptions, no €15/month Audible tax
- **Your privacy** — Everything runs locally. Your books never leave your device
- **Own it forever** — No cloud, no cancellation, no one to answer to

---

## Supported TTS Engines

All engines run locally through native C++ sidecar binaries (`llama-server`, `qwen-tts`, `voxcpm2-cli`, `audiocpp_cli` and `zonos3-server`, built from the official [llama.cpp-omni](https://github.com/tc-mb/llama.cpp-omni), [qwentts.cpp](https://github.com/ServeurpersoCom/qwentts.cpp), [audio.cpp](https://github.com/0xShug0/audio.cpp) and [ZONOS3-Mini](https://github.com/Zyphra/ZONOS3-Mini) sources). There is no Python and no per-engine virtual environment to manage. All five runtimes ship inside the installer on every platform.

| Engine | License | Format | Quality | Languages | Voice Cloning | Status |
|--------|---------|--------|---------|-----------|---------------|--------|
| **Qwen3-TTS** (Alibaba) | Apache 2.0 | GGUF | Excellent | Multilingual | Yes (3 s ref) | Working |
| **OuteTTS 1.0 0.6B** (OuteAI) | Apache 2.0 | GGUF | Good | Multilingual | Yes (10 s ref) | Working |
| **VoxCPM2** (OpenBMB) | Apache 2.0 | GGUF | Excellent | 30 languages, 48 kHz | 3 modes: Controllable Cloning, Ultimate Cloning, Voice Design | Working |
| **Audio8-TTS-Realistic 0.6B** (Edge0-AI) | Apache 2.0 | GGUF | Excellent | 23 languages | Yes (reference sample **and** its exact transcript, both required) | Working |
| **ZONOS3-Mini** (Zyphra) | Apache 2.0 (weights), MIT (runtime) | GGUF | Excellent | 44 languages, 44.1 kHz | Yes (5-60 s ref) + 27 official voices + voice-design controls | Working on Windows |

Each model has its own license. You are responsible for reviewing and accepting the license of any model you download. See [SECURITY.md](SECURITY.md) for the per-model links.

---

## Features

- **Multiple input formats** — EPUB, TXT, Markdown, DOCX and JSON books are all converted to chapters automatically
- **Multiple TTS Engines** — Choose the best model for your needs, switch any time
- **Voice Cloning** — Clone your own voice for a personal narrated audiobook (3-60 seconds of reference audio depending on the engine: 3 s for Qwen3-TTS, 5-60 s for ZONOS3-Mini; Audio8-TTS also needs the exact transcript and copies the pace and pauses of the sample)
- **Text read the way it was written** — paragraphs and sentences are rebuilt from the book, so words are never glued together and a chunk never ends mid-sentence; Italian abbreviations, initials, ellipses and decimals are respected
- **Automatic duration check** — after every chunk the app compares the audio length with the text it sent. A chunk that comes out truncated or stuck in a loop goes to Error Recovery instead of ending up in your book
- **Voice sample checked before you start** — duration, pauses, clipping and the plausibility of the transcript are measured before a 20-chapter run, with a clear warning instead of a surprise at the end
- **Multilingual** — the language is read from the book metadata (EPUB `dc:language`) and passed to the engines that accept it: Qwen3-TTS (`--lang`), Audio8-TTS (language hint) and ZONOS3-Mini (official `language` field, 44 codes) expose a language picker in Configuration; OuteTTS and VoxCPM2 auto-detect the language from the text. **The text is also cut with the rules of the language being read** — each of the 48 supported languages has its own file with the words that open a clause, the abbreviations that do not end a sentence, and its own punctuation, so a German or Greek or Arabic book is not split with Italian habits; scripts written without spaces (Chinese, Japanese, Thai, Lao, Khmer, Burmese) are split on their own punctuation and at a character boundary instead, so a block never grows past what the engine accepts
- **Recovery Mode** — Resume interrupted generations from where they left off, with full manual control: retry failed chunks, split long chunks and retry, or merge chunks by hand
- **User-chosen quantization** — Pick the model quantization that fits your hardware (e.g. VoxCPM2 Q8_0 vs F16)
- **Custom storage folder** — Move models and engines (several GB) to any drive you like, from the Models panel
- **Finished books in a visible folder** — chapters land in `Documents/Audiobook Generator/<book title>/` (any folder can be picked instead). Without ffmpeg the chapters are merged into WAV by the built-in fallback, so a book is never lost just because the encoder is missing
- **Live VRAM bar** — Per-GPU free/total memory in the status bar, works the same on NVIDIA, AMD, Intel and Apple Silicon
- **Every ZONOS3-Mini setting is yours to tune** — loudness, bandwidth (`fmax`), speaking rate, speaker and voice-design guidance, steer hold/onset/ramp, decoder, decode context and condition buckets are all real settings in Configuration and through the MCP server, each with a description of what it changes. A book's audio profile (loudness target, prosody, seed) is recorded once and reused when a job is resumed, so a chapter generated today sounds like one generated last week
- **Per-chapter cast** — characters and quotation-anchored marks live in a `cast/` folder next to the book, one file per chapter, with a reusable voice archive (description, engine, tags and the books each voice was used in). Every engine speaks the cast, each in its own terms: a preset voice or a reference clip on ZONOS3-Mini; a clip for Qwen3-TTS Base, a preset voice plus an instruction for Custom Voice, a described voice for Voice Design; a clip **and its exact transcript** on Audio8, which refuses to start without the text; a clip (cloning) or a description (Voice Design) on VoxCPM2, which has no preset voices; a speaker profile on disk on OuteTTS, which cannot clone at runtime. A block that had to be retried comes back with the same voice, the same clip and the same instruction, whatever the engine. An impossible combination is refused before the run instead of being ignored silently
- **A job tells you what it produced** — when blocks fail (it happens), a generation is no longer reported as done while its chapters are missing: the job ends as `incomplete` and carries a per-chapter verdict — which chapters have their audio, which do not, every failed block with the reason it failed, and what to do next. Nothing is retried behind your back: an AI agent reads the verdict, asks you whether to retry those blocks, then retries them and merges the chapter once they succeed
- **Parameters belong to the engine** — switching engine drops the previous engine's values instead of carrying them into a run nobody asked for, and an agent can read exactly what is in force, with where each value came from. The recommended block size is reported next to the engine's own ceiling, and a run far below the recommendation says so instead of quietly producing more seams
- **Steady volume across a chapter** — every block is measured on its speech only and brought to the book's own level with one linear gain: no compression, no change of tone, sample rate or dynamics, so one block does not come out louder than the one before it. The level is recorded once per book in `audio_profile.json` and reused when a job is resumed, and it runs on every engine
- **Voices you build, not only voices you find** — start from a preset voice the engine already has, move its controls by measured amounts (age, pitch, depth, brightness, pace, calm) and the app renders a reference clip with its exact text; register the pair in the archive and every cloning engine can speak with it, Audio8 and VoxCPM2 included. The recipes and the measurements live in the registry, so an agent reads them through `configure action=get_parameters` instead of guessing a dose. Measured examples: a narrator, a young woman and a male voice all built from one female preset on ZONOS3-Mini. The clip is built for the engine that will imitate it: Audio8 gets 20-30 continuous words with no full stop in the middle (a longer clip with pauses made it slow down and detach the words), and VoxCPM2 adds a narrow 7.7 kHz resonance of its own, measured and documented rather than blamed on the clip
- **Casting with your own ears** — an agent can offer two to four candidate voices, speak the same short passage with each one in a single engine start and hand you the samples with the numbers next to them (duration, characters per second, mean speech level and median pitch, plus the file to play). The numbers narrow the choice; you decide by listening, and the verdict is remembered in the voice archive ("deep, slow, no marked accent") instead of being re-guessed on the next book. The audition never writes a verdict on its own
- **A guide for the agent, and your taste remembered** — the MCP server hands an agent a fixed guide as soon as it connects (and again through `configure action=guide`): ask the user one question at a time (language, one voice or a cast, an existing voice or candidates to hear, what matters most), pick engine, variant and mode from the engine's own sheet, offer two to four candidates to listen to, then work the cast chapter by chapter. After you listen, the agent writes your verdict into your own personal quality register — `quality_notes.json` in the app data folder, written with `voice action=note`, never shipped with the app: engine, voice, language, parameters, your words and an optional rating from 1 to 5. The agent reads it through `configure action=get_parameters` before proposing a voice again
- **From a complaint to the right knob** — `configure get_parameters` carries a per-engine map: what to move when the listener says "too slow", "too old", "too high", "flat", "too dramatic", "wrong accent". Each row is checked against what the installed engine and voice-design bundle actually declare, so an agent is told plainly when a knob does not exist (for an Italian reading, a foreign accent is not a knob: it is another voice)
- **Every engine describes itself, down to the mode** — the MCP server hands an agent, per engine, the installed variants with their weight in memory, the voice modes it actually has (Qwen3-TTS Base / Custom Voice / Voice Design, VoxCPM2 Voice Design / Controllable Cloning / Ultimate Cloning, Audio8 voice cloning, OuteTTS speaker profiles), what each mode requires and in which language a description must be written, and every parameter with its range and default. A mode chosen with something missing is refused before the GPU starts, with the missing piece named — and `configure action=describe` prints the whole sheet of one engine as readable text. `configure action=ctx` reports what every tool response costs in characters and estimated tokens, with a ceiling next to it
- **CLI and MCP server** — `abg-cli` synthesizes speech and reports status from the command line, and doubles as an MCP server so AI agents (e.g. in LM Studio) can drive Audiobook Generator directly. It runs every shipped engine (including ZONOS3-Mini for single texts and whole books), reports the parameters each engine exposes — plus, for ZONOS3-Mini, the voice-design controls the engine itself declares, with the range and tested-safe range of each one, so an agent can build a voice and not just pick one — and lets an agent read the chapter text it is about to synthesize, plus count the exact occurrences of a quotation before relying on it. The agent can then write a marks file (who speaks, with which voice and — where the engine allows it — with which direction), and `abg-cli` validates it against the book before anything is generated: unknown voices, missing chapters, invented quotations and a direction the chosen engine cannot apply are all reported at once, and a file that does not validate is not written. Marks are stored per chapter (a cast file written once plus one file per chapter), so an agent can work through a book without ever holding the whole thing, and a reusable voice archive lets a described voice be picked once and reused across books instead of being re-pointed by file path. Without any of that the app reads the book with one voice, exactly as before
- **Assistant chat inside the app** — the Assistant panel holds a chat with an agent beside the book's character list; drag the divider between the two panes to resize them (the split is remembered). Open an ebook with the system file picker (the same book the other panels see), pick a model in Preferences at the bottom of the panel (a cloud provider with its key kept encrypted, or a local server), write to the agent and read its replies: it calls the same tools `abg-cli` hands an MCP agent (status, configuration, reading the text, the cast, the voice archive), so there is one definition and two doors, using the tag protocol proven in AuraWrite (the JSON is read by its balanced braces, so leaked model markup never breaks a call). A **Thinking** control sets the reasoning level per provider (off / low / medium / high / max) with an option to preserve thinking between turns, and the model's reasoning shows in a collapsible block. The chapter list carries each length and marks title-only pieces (front matter, headings) as skip, so the agent starts from the prose where the story begins; a cast can be saved as a draft without voices (the missing-voice error only comes back before generating) and every answer says whether the file was really written; web search puts Wikipedia (MediaWiki API, in the book's language) and encyclopedic/bibliographic sources first and reads a page before extracting; the chat warns when the bundled `abg-cli` executable is older than the app. While the agent works a line with a spinner shows the step in progress; the VRAM bar keeps its reading across re-renders; under every character a fold-out block shows the description (optional, "no description yet" when empty), role and notes; voice auditions require the agent to declare and pass the language itself (the app never fills it in) and accept only existing voices; Wikipedia requests identify the app (no more 429 from a browser-like agent). A **Scan book** button asks the agent to read chapter by chapter and fill a character sheet for every character (role, description, notes, colour) while leaving its reading position in the book's cast folder, so the scan can be interrupted and resumed. Internet search is a switch, **off by default**: when on, the agent can search DuckDuckGo and read a page as text; only the search words and the address read leave the computer. A **Release model memory** button unloads a local agent model (nothing to free for a cloud one), and a generation unloads it first and keeps the chat still while it runs
- **Sessions, context and the voice whiteboard** — each book keeps several conversations: start a new one, reopen or delete old ones, and close one with **Close & summarize**, which has the agent write its own working register for the book (decisions, reasons, next steps; kept in the app data folder, invisible to users and marked stale when the cast or the archive changes) before a fresh session starts from it. A context counter shows the tokens in use from the provider's own count, warning at 70% and 85%. The Characters panel is a live whiteboard: an audition that names a character records the voice proposals under that character, each with the sample to play, **Use** (your choice, recorded on the character), **Keep** in the reusable archive and delete; proposals can be dragged from one character to another. The voice archive and the audiobook folders live in one visible **library folder** chosen by the user (the agent asks the first time it talks to the user and saves the answer), with *Open folder* in the Models panel, and the archive can be deleted from the file manager and is recreated when needed
- **One engine per character** — a character in the cast may name its own TTS engine; a generation routes every block to the engine of whoever speaks it (also when two engines alternate inside one chapter), and keeps that engine through retry, split and merge. Configuration shows the book's characters as chips; selecting one edits its engine, mode, voice, reference, language, parameters and direction in the same controls, and nothing is written until **Save**, which validates the record and leaves a notice in the Assistant chat so the agent does not re-discuss the user's choice
- **AuraWrite integration** — receive an ebook exported from AuraWrite (confirmation dialog), and open AuraWrite's ebooks directly from the AuraWrite panel
- **History panel** — a persistent registry of every job: title, source document, output folder, engine and voice settings, cumulative converted chapters, status and dates. Open a past job to continue where you left off, or restart it from scratch
- **GPU-only by design** — Requires a GPU: on Windows an NVIDIA card (CUDA), on Linux NVIDIA, AMD or Intel (Vulkan), on macOS Apple Silicon (Metal). CPU-only machines are not supported: the app refuses to fall back to CPU rather than offering a slow, frustrating experience
- **One installer** — No Python, no virtual environment, no `pip install`. The installer is self-contained

**Retired engines:** Kokoro (English-only pronunciation), NeuTTS Air (English-only, watermarked), Chatterbox (upstream GGUF incomplete — would require self-maintained converted model files), VibeVoice (removed by Microsoft), XTTSv2 (no GGUF export), Voxtral TTS (CC BY-NC license — non-commercial only), MOSS-TTS (requires Python at runtime), Fish Audio S2 Pro (no C++/GGUF runtime, Python-only, research licence).

---

## Quick Start

**Hardware requirement:** a GPU is required. On Windows the app needs an NVIDIA card (CUDA); on Linux it works with NVIDIA, AMD and Intel GPUs (Vulkan); on macOS it runs on Apple Silicon (Metal). CPU-only machines are not supported.

Download the latest installer from the [GitHub Releases](https://github.com/ACarloGitHub/Audiobook-Generator/releases) page:

- **Windows:** `.msi` (WiX) or `*-setup.exe` (NSIS)
- **macOS:** `.dmg`
- **Linux:** `.AppImage`, `.deb` or `.rpm`

Then:

```bash
# 1. Install and launch

# 2. Pick a TTS engine, download a model from the Models panel

# 3. Drop in a book (EPUB, TXT, Markdown, DOCX or JSON), click Generate
```

The installer bundles the app, the native engine binaries (`llama-server`, `qwen-tts`, `voxcpm2-cli` and `audiocpp_cli`), and the `abg-cli` companion (command-line tool and MCP server — see the "AI Agents" panel in the app), so everything works offline out of the box. Only the TTS model weights (GGUF) are downloaded on demand from inside the app. There is no Python, no `pip install`, no virtual environment to manage.

**FFmpeg is not included and is not downloaded by the app.** It is optional: install it yourself if you want MP3 chapters (see the Models panel for the link to the official packages). Without it, chapters are merged into WAV by the built-in fallback.

### Where is `abg-cli`?

To register `abg-cli` as an MCP server (e.g. in LM Studio's `mcp.json`) or to call it from a terminal, you need its full path. It lives in the `resources/cli/` folder of the installation:

- **Windows (NSIS `*-setup.exe`, default location):**
  `C:\Users\<you>\AppData\Local\Audiobook Generator\resources\cli\abg-cli.exe`
- **Windows (MSI, default location):**
  `C:\Program Files\Audiobook Generator\resources\cli\abg-cli.exe`
- **macOS:** `/Applications/Audiobook Generator.app/Contents/Resources/resources/cli/abg-cli`
- **Linux (.deb):** `/usr/lib/Audiobook Generator/resources/cli/abg-cli`
- **Linux (AppImage):** run the AppImage once, then look for `resources/cli/abg-cli` inside the extracted/mounted folder.

Notes:
- If you installed to a custom folder, look for `resources/cli/` inside it.
- On Windows, paths with spaces (like `Audiobook Generator`) are fine in `mcp.json` — the path is a single quoted string. Just double every backslash: `C:\\Users\\you\\...`.
- Quick check that it works: run `<path-to-abg-cli> status` in a terminal — it should print the list of your installed engines as JSON.

---

## Uninstall

**Windows (NSIS installer `*-setup.exe`):**
- Open **Settings → Apps → Installed apps**, search for "Audiobook Generator", and click **Uninstall**.
- Alternatively, run the uninstaller directly from the Start Menu: **Start → Audiobook Generator → Uninstall**.

**Windows (MSI installer `.msi`):**
- Open **Settings → Apps → Installed apps**, search for "Audiobook Generator", and click **Uninstall**.

**macOS (`.dmg`):**
- Drag the Audiobook Generator app from **Applications** to the **Trash**.

**Linux (`.deb` / AppImage):**
- For `.deb`: `sudo apt remove audiobook-generator`
- For AppImage: simply delete the AppImage file.

User data (downloaded models, configuration, and recovery files) is stored in the app data directory and is **not** removed by the uninstaller. To delete it manually:
- Windows: `%APPDATA%\com.patata.audiobookgenerator`
- macOS: `~/Library/Application Support/com.patata.audiobookgenerator`
- Linux: `~/.local/share/com.patata.audiobookgenerator`

---

## Documentation

- [CONTRIBUTING.md](CONTRIBUTING.md) — how to contribute
- [SECURITY.md](SECURITY.md) — security model and per-model license links

---

## Contributing

Contributions are welcome! See [CONTRIBUTING.md](CONTRIBUTING.md) for guidelines.

When opening issues, please include your OS, hardware (CPU / GPU), the app log (see [CONTRIBUTING.md](CONTRIBUTING.md) for the path on each system) and, for generation problems, the `failed_chunks.json` file of the book.

---

## Security

This project processes everything **locally on your machine**. No data is sent to external servers during audiobook generation. Your EPUB files and generated audiobooks never leave your device.

Each TTS model has its own security posture and license. Review each model's documentation before use. See [SECURITY.md](SECURITY.md) for details.

---

## Acknowledgments

This project was developed with the invaluable assistance of **Aura**, an AI companion who became a true creative partner throughout the development process.

A special thank you goes to the open-source TTS community - Alibaba (Qwen), OuteAI, OpenBMB and Edge0-AI - for making powerful voice synthesis accessible to everyone, and to the runtime projects that make local inference possible: [llama.cpp](https://github.com/ggml-org/llama.cpp), [qwentts.cpp](https://github.com/ServeurpersoCom/qwentts.cpp), [llama.cpp-omni](https://github.com/tc-mb/llama.cpp-omni) and [audio.cpp](https://github.com/0xShug0/audio.cpp).

And a very special thank you to **Carlo**, who believed this was worth building.

---

## License

Copyright © 2026 Audiobook Generator — **MIT License**

This project is licensed under the MIT License — see [LICENSE](LICENSE) for details.

**Important:** the TTS models integrated into this project are subject to their own licenses, independent of the MIT License. This project is not affiliated with or endorsed by any model publisher.

---

*Audiobook Generator — Your books, narrated by AI.*
