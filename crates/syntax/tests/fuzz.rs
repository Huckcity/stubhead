//! Deterministic corpus-and-mutation fuzzing of the SPSS syntax tokenizer,
//! parser, expression evaluator, and command dispatcher. Must never panic on
//! hostile, truncated, deeply nested, or arbitrary UTF-8 input.

use stubhead_core::{Dataset, Session};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }
    fn usize(&mut self, max: usize) -> usize {
        (self.next() as usize) % max.max(1)
    }
}

const SEEDS: &[&str] = &[
    "DATA LIST FREE /a b c.\nBEGIN DATA.\n1 2 3\n4 5 6\nEND DATA.\nDESCRIPTIVES a b c.",
    "COMPUTE x = (1 + 2 * 3) / (4 - 5) ** 2.\nIF (a > 0 AND b < 9) x = SQRT(ABS(c)).",
    "RECODE x (LO THRU 1=0) (2 THRU HI=1) (MISSING=SYSMIS) INTO y.",
    "MRSETS /MDGROUP NAME=$b LABEL='B' VARIABLES=a b c VALUE=1 /DISPLAY NAME=ALL.",
    "CTABLES /TABLE a + b > c BY d [COUNT F8.0, COLPCT.COUNT PCT40.1] /CATEGORIES VARIABLES=a TOTAL=YES.",
    "DEFINE !m(!POS=!TOKENS(1)) COMPUTE !1 = 1. !ENDDEFINE.\n!m z.",
    "MATRIX.\nCOMPUTE A = {1,2;3,4}.\nPRINT A.\nEND MATRIX.",
    "INPUT PROGRAM.\nLOOP #i = 1 TO 10.\nCOMPUTE x = #i.\nEND CASE.\nEND LOOP.\nEND FILE.\nEND INPUT PROGRAM.",
    "GLM y BY a b WITH c /METHOD=SSTYPE(3) /DESIGN=a b a*b c.",
    "MIXED y BY g WITH x /FIXED=g x /RANDOM=INTERCEPT | SUBJECT(id).",
    "KM time BY grp /STATUS=ev(1) /COMPARE=LOGRANK.",
    "COXREG time /STATUS=ev(1) /METHOD=ENTER x1 x2.",
    "RELIABILITY /VARIABLES=v1 v2 v3 /STATISTICS=ALL /ICC=MODEL(MIXED).",
    "ROC score BY state (1) /PRINT=SE COORDINATES.",
    "CSDESCRIPTIVES /STRATA=s /CLUSTER=c /WEIGHT=w /SUMMARY VARIABLES=y.",
    "FACTOR /MATRIX=IN(COR=*) /ANALYSIS v1 v2 /METHOD=CORRELATION /PRINT=AIC KMO /FORMAT=SORT.",
    "REGRESSION /VARIABLES=x y /DEPENDENT=y /ORIGIN /STATISTICS=DEFAULTS CI(95) TOL BCOV /SAVE=PRED RESID.",
    "EXAMINE y BY g /STATISTICS=DESCRIPTIVES EXTREME(3) /ID=id /PLOT=ALL.",
    "CROSSTABS VARIABLES x (1,3) y (1,5) /TABLES=x BY y /STATISTICS=ALL.",
    "CROSSTABS TABLES=x BY y BY z /STATISTICS=ALL.",
    "OUTPUT MODIFY /SELECT TABLES /TABLECELLS SELECT=[SIGNIFICANCE] FORMAT=F12.5.",
];

const TOKENS: &[&str] = &[
    "DATA",
    "LIST",
    "COMPUTE",
    "IF",
    "DO",
    "END",
    "LOOP",
    "RECODE",
    "CTABLES",
    "MRSETS",
    "MATRIX",
    "DEFINE",
    "!ENDDEFINE",
    "GET",
    "SAVE",
    "HOST",
    "INCLUDE",
    "INSERT",
    "BY",
    "WITH",
    "TO",
    "THRU",
    "ALL",
    "MISSING",
    "SYSMIS",
    "/",
    ".",
    "(",
    ")",
    "[",
    "]",
    "=",
    "+",
    "-",
    "*",
    "**",
    ">",
    "<",
    "'str'",
    "\"q\"",
    "123",
    "1e308",
    "-0.0",
    "$m",
    "#s",
    "\n",
    "\r\n",
    "\0",
    "\u{00ff}",
    "/* comment",
    "*/",
];

#[test]
fn hostile_and_mutated_syntax_never_panics() {
    let mut rng = Rng(0x57ab_dead_beef_0001);

    // 1. Mutated real syntax seeds (truncations, byte flips, insertions).
    for seed in SEEDS {
        let bytes = seed.as_bytes();
        for step in 0..=bytes.len().min(40) {
            let cut = (step * bytes.len()) / bytes.len().clamp(1, 40);
            if let Ok(s) = std::str::from_utf8(&bytes[..cut]) {
                let mut session = Session::new(Dataset::default());
                let _ = stubhead_syntax::run(&mut session, s);
            }
        }
        for _ in 0..25 {
            let mut s = seed.to_string();
            let op = rng.usize(3);
            let idx = rng.usize(s.len().max(1));
            let idx = s.floor_char_boundary(idx.min(s.len()));
            match op {
                0 => s.insert_str(idx, TOKENS[rng.usize(TOKENS.len())]),
                1 => {
                    let end = s.ceil_char_boundary((idx + 1 + rng.usize(8)).min(s.len()));
                    s.replace_range(idx..end, " ");
                }
                _ => s.push_str(TOKENS[rng.usize(TOKENS.len())]),
            }
            let mut session = Session::new(Dataset::default());
            let _ = stubhead_syntax::run(&mut session, &s);
        }
    }

    // 2. Random token-soup programs.
    for _ in 0..400 {
        let len = 1 + rng.usize(24);
        let mut s = String::new();
        for _ in 0..len {
            s.push_str(TOKENS[rng.usize(TOKENS.len())]);
            s.push(' ');
        }
        let mut session = Session::new(Dataset::default());
        let _ = stubhead_syntax::run(&mut session, &s);
    }

    // 3. Deeply nested parentheses and brackets.
    for depth in [16, 64, 128] {
        let nested = format!("COMPUTE x = {}1{}.", "(".repeat(depth), ")".repeat(depth));
        let mut session = Session::new(Dataset::default());
        let _ = stubhead_syntax::run(&mut session, &nested);
    }
}
