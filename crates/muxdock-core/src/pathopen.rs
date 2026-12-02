//! Pure risk classification for opening a clicked file.
//!
//! Plain single-click now opens a path (no modifier), so an incidental click on
//! a path can launch a file. This guards the two cases worth a confirm prompt:
//! a **large** file (≥ [`OPEN_CONFIRM_MAX_BYTES`]) and an **unknown/executable
//! binary** (an extension not in the recognized text/code/media/doc/archive
//! allowlist). Recognized types — source code, images, PDF, audio/video, office
//! docs, archives — open directly; so do extensionless files (READMEs,
//! Makefiles, dotfiles), which are usually text and never *execute* via the OS
//! `open` handler. All logic is pure so it can be unit-tested and reused by the
//! local and SSH open paths alike.

/// Files at or above this size prompt a confirm before opening (local + SSH).
pub const OPEN_CONFIRM_MAX_BYTES: u64 = 25 * 1024 * 1024;

/// Why opening a file should prompt first. `needs_confirm() == false` means open
/// directly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenConfirm {
    /// `Some(size_bytes)` when the file is at/over [`OPEN_CONFIRM_MAX_BYTES`].
    pub too_large: Option<u64>,
    /// True when the extension is not a recognized safe type — an unknown or
    /// executable binary.
    pub binary: bool,
}

impl OpenConfirm {
    /// Whether either condition warrants a confirm dialog.
    #[must_use]
    pub fn needs_confirm(&self) -> bool {
        self.too_large.is_some() || self.binary
    }
}

/// Classify a file by name (for its extension) and size.
#[must_use]
pub fn classify_open(name: &str, size: u64) -> OpenConfirm {
    OpenConfirm {
        too_large: (size >= OPEN_CONFIRM_MAX_BYTES).then_some(size),
        binary: !is_recognized_safe(name),
    }
}

/// Whether `name`'s extension is a known text/code/config/data, image,
/// document, audio/video, or archive type — safe to open without a prompt.
///
/// A file with **no extension** (`README`, `Makefile`) or a leading-dot name
/// (`.gitignore`, `.env`) is treated as safe: it is usually text, and the OS
/// `open`/`xdg-open`/`ShellExecute` handler routes it to a viewer rather than
/// executing it. Anything with an unrecognized extension (`.bin`, `.dat`,
/// `.xyz`) or an executable/script one (`.exe`, `.dll`, `.so`, `.bat`, `.ps1`,
/// `.sh`, …) is *not* in the allowlist and so reads as binary → confirm.
#[must_use]
pub fn is_recognized_safe(name: &str) -> bool {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let trimmed = base.trim_end_matches('/');
    match trimmed.rsplit_once('.') {
        // No `.` at all, or a leading-dot dotfile (empty stem) → benign.
        None | Some(("", _)) => true,
        Some((_, ext)) => {
            let ext = ext.to_ascii_lowercase();
            SAFE_EXTS.contains(&ext.as_str())
        }
    }
}

/// Recognized "safe to open directly" extensions (lowercase). Generous on
/// purpose — a missed text type costs one extra confirm, never an open it
/// shouldn't. Executables / scripts are deliberately absent so they confirm.
const SAFE_EXTS: &[&str] = &[
    // Plain text / markup / docs-as-text
    "txt",
    "text",
    "md",
    "markdown",
    "mkd",
    "mdx",
    "rst",
    "adoc",
    "asciidoc",
    "org",
    "log",
    "prompt",
    "readme",
    "license",
    "rtf",
    "tex",
    "bib",
    "sty",
    "cls",
    // Data / config
    "csv",
    "tsv",
    "json",
    "json5",
    "jsonl",
    "ndjson",
    "yaml",
    "yml",
    "toml",
    "ini",
    "cfg",
    "conf",
    "config",
    "env",
    "properties",
    "plist",
    "xml",
    "xsd",
    "dtd",
    "csproj",
    "props",
    "editorconfig",
    "lock",
    "diff",
    "patch",
    // Bioinformatics / genomics — plain-text formats only. The binary siblings
    // (.bam/.bcf/.cram/.bai/.crai/.csi/.tbi, and the PLINK-binary .bed) are
    // deliberately absent so they still confirm.
    "vcf",  // Variant Call Format (BCF is its binary form)
    "gvcf", // genomic VCF
    "sam",  // Sequence Alignment Map (BAM is its binary form)
    "gff",
    "gff3",
    "gtf",
    "bedgraph",
    "wig",
    "fasta",
    "fa",
    "fna",
    "faa",
    "ffn",
    "fastq",
    "fq",
    "nwk",
    "newick",
    // Web
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "styl",
    "vue",
    "svelte",
    "astro",
    // Code
    "js",
    "mjs",
    "cjs",
    "jsx",
    "ts",
    "tsx",
    "rs",
    "py",
    "pyi",
    "pyw",
    "rb",
    "go",
    "java",
    "kt",
    "kts",
    "scala",
    "groovy",
    "gradle",
    "c",
    "h",
    "i",
    "cc",
    "cpp",
    "cxx",
    "hpp",
    "hh",
    "hxx",
    "cs",
    "swift",
    "m",
    "mm",
    "php",
    "phtml",
    "pl",
    "pm",
    "pod",
    "lua",
    "sql",
    "r",
    "jl",
    "dart",
    "clj",
    "cljs",
    "cljc",
    "edn",
    "ex",
    "exs",
    "erl",
    "hrl",
    "hs",
    "lhs",
    "ml",
    "mli",
    "fs",
    "fsx",
    "fsi",
    "vb",
    "pas",
    "d",
    "nim",
    "zig",
    "v",
    "sv",
    "vhd",
    "vhdl",
    "cmake",
    "mk",
    "make",
    "graphql",
    "gql",
    "proto",
    "thrift",
    "rmd",
    "ipynb",
    // Images
    "png",
    "jpg",
    "jpeg",
    "jfif",
    "gif",
    "bmp",
    "webp",
    "svg",
    "ico",
    "icns",
    "tiff",
    "tif",
    "avif",
    "heic",
    "heif",
    "psd",
    // Documents
    "pdf",
    "doc",
    "docx",
    "ppt",
    "pptx",
    "xls",
    "xlsx",
    "xlsm",
    "odt",
    "ods",
    "odp",
    "epub",
    "pages",
    "numbers",
    "key",
    // Audio / video
    "mp3",
    "wav",
    "flac",
    "aac",
    "ogg",
    "oga",
    "m4a",
    "opus",
    "wma",
    "aiff",
    "mid",
    "midi",
    "mp4",
    "m4v",
    "mkv",
    "mov",
    "avi",
    "webm",
    "wmv",
    "flv",
    "mpg",
    "mpeg",
    "3gp",
    "ts",
    // Archives
    "zip",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "tbz",
    "xz",
    "txz",
    "7z",
    "rar",
    "zst",
    "lz",
    "lz4",
];

#[cfg(test)]
mod tests {
    use super::*;

    const BIG: u64 = OPEN_CONFIRM_MAX_BYTES + 1;

    #[test]
    fn recognized_text_code_media_docs_open_directly() {
        for n in [
            "main.rs",
            "notes.md",
            "next82.prompt",
            "data.json",
            "report.pdf",
            "photo.PNG", // case-insensitive
            "clip.mp4",
            "sheet.xlsx",
            "diagram.svg",
            "bundle.tar.gz", // multi-dot → last ext `gz`
        ] {
            assert!(is_recognized_safe(n), "{n} should be safe");
            assert!(!classify_open(n, 1_000).needs_confirm(), "{n} no confirm");
        }
    }

    #[test]
    fn bioinformatics_text_formats_open_directly() {
        // VCF & friends are plain text — a clicked `.vcf` must open directly,
        // not pop the binary confirm (from a user report).
        for n in [
            "calls/run1.vcf",
            "sample.gvcf",
            "aln.sam",
            "genes.gff3",
            "anno.gtf",
            "ref.fasta",
            "ref.fa",
            "reads.fastq",
            "reads.fq",
            "coverage.bedgraph",
            "tree.nwk",
        ] {
            assert!(is_recognized_safe(n), "{n} should be safe text");
            assert!(!classify_open(n, 1_000).needs_confirm(), "{n} no confirm");
        }
        // Binary genomics siblings must still confirm.
        for n in ["aln.bam", "calls.bcf", "aln.cram", "geno.bed"] {
            assert!(!is_recognized_safe(n), "{n} should still confirm");
        }
    }

    #[test]
    fn extensionless_and_dotfiles_open_directly() {
        for n in [
            "README",
            "Makefile",
            "Dockerfile",
            ".gitignore",
            ".env",
            "src/LICENSE",
        ] {
            assert!(is_recognized_safe(n), "{n} should be safe");
        }
    }

    #[test]
    fn unknown_and_executable_extensions_confirm() {
        for n in [
            "blob.bin",
            "data.dat",
            "thing.xyz",
            "app.exe",
            "lib.dll",
            "mod.so",
            "run.bat",
            "deploy.ps1",
            "setup.sh",
            "image.dmg",
            "pkg.msi",
        ] {
            assert!(!is_recognized_safe(n), "{n} should be binary");
            let c = classify_open(n, 1_000);
            assert!(
                c.binary && c.needs_confirm(),
                "{n} should confirm as binary"
            );
        }
    }

    #[test]
    fn large_file_confirms_even_when_recognized() {
        let c = classify_open("video.mp4", BIG);
        assert_eq!(c.too_large, Some(BIG));
        assert!(!c.binary); // recognized type
        assert!(c.needs_confirm());
    }

    #[test]
    fn large_and_binary_sets_both() {
        let c = classify_open("dump.bin", BIG);
        assert_eq!(c.too_large, Some(BIG));
        assert!(c.binary);
    }

    #[test]
    fn small_recognized_is_direct() {
        assert_eq!(classify_open("a.txt", 10), OpenConfirm::default());
    }

    #[test]
    fn boundary_at_threshold_is_large() {
        // Exactly at the threshold counts as large (>=).
        assert!(
            classify_open("a.txt", OPEN_CONFIRM_MAX_BYTES)
                .too_large
                .is_some()
        );
        assert!(
            classify_open("a.txt", OPEN_CONFIRM_MAX_BYTES - 1)
                .too_large
                .is_none()
        );
    }

    #[test]
    fn trailing_dot_or_empty_ext_confirms() {
        // `foo.` has an empty extension — not recognized → binary.
        assert!(!is_recognized_safe("foo."));
    }

    #[test]
    fn windows_path_basename_is_used() {
        assert!(is_recognized_safe(r"C:\Users\me\notes.md"));
        assert!(!is_recognized_safe(r"C:\tools\thing.bin"));
    }
}
