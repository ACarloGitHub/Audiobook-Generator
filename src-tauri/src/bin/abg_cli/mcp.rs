//! mcp tools of abg-cli.
use super::*;

pub(crate) fn mcp_tools() -> serde_json::Value {
    serde_json::json!([
        {
            "name": "get_status",
            "description": "Get status: folders, GPU devices, installed TTS engines and models.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "configure",
            "description": "Configure the synthesis session (persists). Actions: list_engines, list_voices, get_parameters, set, describe, ctx, guide, library, set_library (dir = library folder). WORK IN THIS ORDER: (1) list_engines and choose the VARIANT — get_parameters 'variants' lists installed ones, weight; never take the first; (2) set with the engine id; (3) read 'modes': the voice modes, what each requires, which are optional, and the language of a description (VoxCPM2 and Qwen3-TTS Voice Design go in ENGLISH). The active mode is marked; satisfy its requirements first, because a mode missing something is refused before the engine starts, naming it; (4) set only the generation parameters you need, as an object of name -> value, and send voice-design doses in params.steer as a JSON object of cursor id -> number. A 'voice_design' block lists the engine's cursors (id, label, group, range, safe range): read it before shaping a voice. 'complaint_map': the user's file of complaints and changes; read it when the user complains. 'quality_notes': the user's verdicts on voices, engines, languages; read it before proposing; written with voice action=note. get_parameters is COMPACT; detail=full adds the prose (measured effect of every dose, forge table). action=describe prints one engine's sheet as text, no engine started; action=ctx prints the cost of every response; action=guide reprints the guide. Unknown parameter names and out-of-range values are rejected with the accepted range.",
                "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list_engines", "list_voices", "get_parameters", "set", "describe", "ctx", "guide", "library", "set_library"] },
                    "dir": { "type": "string", "description": "set_library: the library folder chosen by the user (books and voices live there)" },
                    "detail": { "type": "string", "enum": ["compact", "full"], "description": "get_parameters: compact (default) is what you act on, full adds the measured prose" },
                    "engine": { "type": "string", "description": "Engine id (see list_engines)" },
                    "voice": { "type": "string", "description": "Preset voice id (see list_voices)" },
                    "language": { "type": "string" },
                    "device": { "type": "string", "description": "get_parameters only: gpu or cpu, used when the engine must be started to read its voice-design controls" },
                    "reference_audio": { "type": "string", "description": "Path to a reference WAV for voice cloning" },
                    "reference_transcript": { "type": "string", "description": "Transcript TEXT of the reference audio (NOT a file path — write the actual words spoken in the reference audio). Required by some engines for good quality voice cloning." },
                    "output_dir": { "type": "string", "description": "Default output folder for generate" },
                    "params": { "type": "object", "description": "Engine parameters as key/value, e.g. {\"temperature\": \"0.7\"}; voice-design doses go in \"steer\" as a JSON object of cursor id -> number" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "cast",
            "description": "Who speaks, and how. Optional (else one voice). All five engines execute it, each in its own terms ('configure action=describe' lists modes). Direction: ZONOS3-Mini 'controls'/'accents', Qwen3-TTS and VoxCPM2 'instruct' (VoxCPM2 English), Audio8/OuteTTS none. set writes the cast once (merges by id; a character may name its own engine; lists empty_sheets); sheet fills a character's sheet (name, role, description, notes, color) or the reading reminder; candidates removes one voice proposal (remove) or clears them (clear); add writes one chapter's marks; show summarises; validate checks ids, archive refs, chapters, quotations, direction. WORKFLOW: book action=text, set, sheet, add.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["set", "sheet", "candidates", "add", "show", "validate"] },
                    "dir": { "type": "string", "description": "Book folder holding cast/ (defaults to the session output_dir)" },
                    "cast": { "type": "array", "description": "set: the characters; each has id, name, optional engine (a TTS engine variant id; without it the book engine applies), and voice_ref (archive id) or voice or reference_audio, plus an optional default direction" },
                    "default_speaker": { "type": "string", "description": "set: the character used where no mark says otherwise" },
                    "path": { "type": "string", "description": "set: a legacy single document to migrate into cast/ + marks/" },
                    "id": { "type": "string", "description": "sheet: the character id; with role, description, notes, color at the top level" },
                    "reading": { "type": "object", "description": "sheet: where the reading got to: {chapter, note}" },
                    "chapter": { "type": "string", "description": "add, show: the exact chapter title" },
                    "marks": { "type": "array", "description": "add: the marks of this chapter; each has quote, occurrence (1 = first), speaker and an optional direction" },
                    "remove": { "type": "string", "description": "candidates: id of the voice candidate to remove" },
                    "clear": { "type": "boolean", "description": "candidates: true removes all the candidates of that character" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "voice",
            "description": "The voice archive, the audition round, the quality register and building a reference voice. A cloned voice needs the TEXT of its recording: with it the clone imitates the delivery, without it only the timbre. BUILDING A REFERENCE VOICE IS YOUR JOB: have a voice that needs no reference read 20-40 words you wrote, take that audio as the clip and the exact text as its transcript, register both with add — the pair works for every cloning engine. Offer this BEFORE asking the user for a recording; one they supply still wins. Actions: add (name, engine, voice or reference_audio, description, tags — the description is where the user's judgement goes), list, show, remove, audition, note. NOTE writes one row to the user's quality register (quality_notes.json, app data): engine, voice or voice_ref, language, optional params, the user's words, optional rating 1-5. Audition: language required, existing voices only (no Voice Design). AUDITION: the same passage (100-600 chars) spoken by 2-4 candidates in one engine start, with duration, rate, level, median pitch and the file to play. The measures narrow the choice, the ear decides; neither audition nor note writes anything on its own. With 'character' the candidates are recorded under that character.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["add", "list", "show", "remove", "audition", "note"] },
                    "id": { "type": "string", "description": "show, remove: the archive id" },
                    "name": { "type": "string", "description": "add: display name" },
                    "description": { "type": "string", "description": "add: what the voice suits, in words (the casting verdict goes here)" },
                    "engine": { "type": "string", "description": "add, audition: engine id (audition falls back to the configured session)" },
                    "language": { "type": "string", "description": "add, audition: language of the voice or of the passage (audition: required — always declare it)" },
                    "voice": { "type": "string", "description": "add: preset voice id of that engine; note: the preset voice the verdict is about" },
                    "voice_ref": { "type": "string", "description": "note: archive id the verdict is about (instead of 'voice')" },
                    "verdict": { "type": "string", "description": "note: what the user said about it, in their own words" },
                    "rating": { "type": "integer", "description": "note: optional score from 1 to 5" },
                    "reference_audio": { "type": "string", "description": "add: path to the reference WAV to copy into the archive" },
                    "transcript": { "type": "string", "description": "add: transcript TEXT of the reference audio" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "add: short labels for list/filter" },
                    "replace": { "type": "boolean", "description": "add: overwrite an existing entry with the same id" },
                    "text": { "type": "string", "description": "audition: the passage every candidate reads (100-600 characters)" },
                    "text_file": { "type": "string", "description": "audition: a UTF-8 file holding the passage" },
                    "character": { "type": "string", "description": "audition: cast character id under which the candidates are recorded (shown in the Characters panel)" },
                    "candidates": { "type": "array", "description": "audition: 2-4 candidates; each is a preset voice id, or an object with voice, voice_ref (archive id) or reference_audio" },
                    "dir": { "type": "string", "description": "audition: book folder that receives cast/auditions/ (defaults to the session output folder)" },
                    "params": { "type": "object", "description": "audition, note: engine parameters involved, validated like configure set" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "synthesize",
            "description": "Synthesize speech to a WAV file. Uses the configured session as fallback for engine, voice, language, reference and parameters.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "engine": { "type": "string", "description": "Engine id (optional if configured)" },
                    "text": { "type": "string", "description": "Text to synthesize" },
                    "text_file": { "type": "string", "description": "Path to a UTF-8 text file (alternative to text)" },
                    "output_path": { "type": "string", "description": "Destination WAV file path" },
                    "voice": { "type": "string" },
                    "language": { "type": "string" },
                    "reference_audio": { "type": "string", "description": "Path to a reference WAV for voice cloning" },
                    "max_chars": { "type": "integer" },
                    "extra": { "type": "object", "description": "Engine parameters, e.g. {\"temperature\": \"0.7\"}" }
                },
                "required": ["output_path"]
            }
        },
        {
            "name": "book",
            "description": "Load a document (epub, txt, md, docx, json) and read it. Actions: load, chapters, text, find. 'text' returns the chapter that will be synthesized, in pages of 'limit' chars: follow 'next_offset', and check 'chunks' for the split. 'find' counts a quotation's exact occurrences (literal match) before anchoring to it.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["load", "chapters", "text", "find", "register"] },
                    "content": { "type": "string", "description": "register: new text of the agent's book register (replaces it); omit to read register + stale flag + live facts" },
                    "path": { "type": "string", "description": "Document path (load)" },
                    "title": { "type": "string", "description": "Book title (load; defaults to the file name)" },
                    "chapter": { "type": "string", "description": "Chapter title (text, find). Omit in 'text' to get the chapter catalogue with lengths" },
                    "offset": { "type": "integer", "description": "text: character offset to start from (default 0)" },
                    "limit": { "type": "integer", "description": "text: characters per page (default 4000, max 20000)" },
                    "quote": { "type": "string", "description": "find: the exact text to look for" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "generate",
            "description": "Generate the audiobook with the configured session (needs a loaded book and an engine). 'start' launches it in the background and returns a job_id; poll 'status'. THE FINAL STATE TELLS THE TRUTH: 'done' only when every chapter produced its audio, 'incomplete' when some did not, 'failed' when the job broke, 'dead' when the worker disappeared. A finished job carries a 'verdict' (one row per chapter, every failed block with its reason, advice). Failed blocks are NORMAL: nothing is retried behind your back. Read the verdict, tell the user which chapters are missing and why, ask before retrying, then recover action=retry and recover action=merge.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["start", "status", "stop"], "description": "start launches generation as a detached background process and returns immediately with a job_id and pid; stop kills a running job by pid; status reads the job state file for progress, completion, or errors." },
                    "job_id": { "type": "string", "description": "Job identifier returned by start (required for status)" },
                    "output_dir": { "type": "string", "description": "Output folder (defaults to the configured one, or the app output folder)" },
                    "chapters": { "type": "array", "items": { "type": "string" }, "description": "Chapter titles to convert (omit for the whole book)" },
                    "max_chars": { "type": "integer", "description": "Chunk size in characters (defaults to the engine limit)" },
                    "delete_intermediate_chunks": { "type": "boolean", "description": "Delete chunk WAV folders after success (kept when failures exist)" }
                },
                "required": ["action"]
            }
        },
        {
            "name": "recover",
            "description": "Repair interrupted generations. list (root_dir): books with failed chunks; retry (book_dir, chapter?): resynthesize failed chunks, returns job_id; status (job_id); merge (book_dir, chapter): rebuild the MP3.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "retry", "merge", "status"] },
                    "job_id": { "type": "string", "description": "Job identifier returned by retry (required for status)" },
                    "root_dir": { "type": "string", "description": "Folder to scan for interrupted books (list)" },
                    "book_dir": { "type": "string", "description": "Output folder of the book (retry, merge)" },
                    "chapter": { "type": "string", "description": "Chapter title (optional for retry, required for merge)" }
                },
                "required": ["action"]
            }
        }
    ])
}

/// What `initialize` answers: the guide travels with it so an agent sees the work
/// order and the question flow before it calls anything.
pub(crate) fn mcp_initialize_result() -> serde_json::Value {
    serde_json::json!({
        "protocolVersion": "",
        "capabilities": { "tools": {} },
        "serverInfo": { "name": "audiobook-generator", "version": env!("CARGO_PKG_VERSION") },
        "instructions": AGENT_GUIDE,
    })
}

pub(crate) async fn mcp_handle(
    pm: &PluginManager,
    req: &serde_json::Value,
) -> Option<serde_json::Value> {
    let method = req.get("method").and_then(|m| m.as_str())?;
    let id = req.get("id").cloned();
    let result: Result<serde_json::Value> = match method {
        "initialize" => Ok(mcp_initialize_result()),
        "ping" => Ok(serde_json::json!({})),
        "tools/list" => Ok(serde_json::json!({ "tools": mcp_tools() })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or_default();
            let name = params .get("name") .and_then(|n| n.as_str()) .unwrap_or("") .to_string();
            let args = params.get("arguments").cloned().unwrap_or_default();
            match dispatch_tool(pm, &name, &args).await {
                Ok(t) => Ok(serde_json::json!({
                    "content": [{ "type": "text", "text": t }],
                    "isError": false
                })),
                Err(e) => Ok(serde_json::json!({
                    "content": [{ "type": "text", "text": format!("{e:#}") }],
                    "isError": true
                })),
            }
        }
        // Notifications and unknown methods: no result.
        _ => return None,
    };

    // Requests without an id are notifications: never reply.
    let id = id?;
    let response = match result {
        Ok(r) => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err(e) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32603, "message": format!("{e:#}") }
        }),
    };
    Some(response)
}

pub(crate) async fn run_mcp(pm: &PluginManager) -> Result<()> {
    use std::io::{BufRead, Write};
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let req: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[abg-cli mcp] invalid JSON: {e}");
                continue;
            }
        };
        if let Some(resp) = mcp_handle(pm, &req).await {
            let mut out = stdout.lock();
            writeln!(out, "{}", resp)?;
            out.flush()?;
        }
    }
    Ok(())
}
