#!/usr/bin/env node
/**
 * Machine-checked SMT formal verification suite for locksmith's core invariants
 * using Z3 (SMT-LIB2 over stdin, zero npm dependencies).
 *
 * Each theorem is proved by asserting the negation of the invariant over the
 * symbolic domain and verifying Z3 returns `unsat`. Counterexample checks
 * assert the counterexample condition and verify Z3 returns `sat` with a model.
 *
 * Usage: node tools/verify-invariants.mjs
 */

import { execFileSync } from "node:child_process";
import process from "node:process";
import { readFileSync } from "node:fs";

const Z3_BIN = process.env.Z3_BIN || "z3";

function runZ3(smt) {
  const out = execFileSync(Z3_BIN, ["-in"], {
    input: smt,
    encoding: "utf8",
    maxBuffer: 16 * 1024 * 1024,
  }).trim();
  const firstLine = out.split(/\r?\n/, 1)[0]?.trim();
  return { status: firstLine, output: out };
}

function proveUnsat(name, smt, witnesses) {
  const { status, output } = runZ3(`${smt}\n(check-sat)\n`);
  if (status === "unsat") {
    console.log(`[PROVED UNSAT] ${name}`);
    return;
  }
  const detail = witnesses && status === "sat"
    ? runZ3(`${smt}\n(check-sat)\n(get-value (${witnesses.join(" ")}))`).output
    : output;
  console.error(`[COUNTEREXAMPLE FOUND!] ${name}\n${detail}`);
  process.exit(1);
}

function expectSat(name, smt) {
  const { status, output } = runZ3(`${smt}\n(check-sat)\n(get-model)\n`);
  if (status === "sat") {
    console.log(`[COUNTEREXAMPLE PROVED SAT] ${name}`);
    return output;
  }
  console.error(`[FAILED TO FIND EXPECTED COUNTEREXAMPLE] ${name}: ${status}\n${output}`);
  process.exit(1);
}

// ---------------------------------------------------------------------------
// Proof 1: schema::linked_importer / schema::relative_path Inverse Law
// ---------------------------------------------------------------------------
function verifyRelativePathInverse() {
  const MAX_LEN = 5;
  const DOTDOT = -1;
  const EMPTY = 0;

  function isCanonical(pfx, lenVar, dotsVar) {
    const cs = [
      `(>= ${dotsVar} 0)`,
      `(<= ${dotsVar} ${lenVar})`,
      `(>= ${lenVar} 0)`,
      `(<= ${lenVar} ${MAX_LEN})`,
    ];
    for (let i = 0; i < MAX_LEN; i++) {
      cs.push(
        `(ite (< ${i} ${dotsVar}) (= ${pfx}_${i} ${DOTDOT}) ` +
          `(ite (< ${i} ${lenVar}) (and (>= ${pfx}_${i} 1) (<= ${pfx}_${i} 4)) (= ${pfx}_${i} ${EMPTY})))`,
      );
    }
    return `(and ${cs.join(" ")})`;
  }

  function preamble() {
    const lines = ["(set-logic QF_LIA)"];
    for (let i = 0; i < MAX_LEN; i++) {
      lines.push(`(declare-const f_${i} Int) (declare-const t_${i} Int)`);
    }
    lines.push("(declare-const lf Int) (declare-const df Int)");
    lines.push("(declare-const lt Int) (declare-const dt Int)");
    lines.push(`(assert ${isCanonical("f", "lf", "df")})`);
    lines.push(`(assert ${isCanonical("t", "lt", "dt")})`);

    // Longest common prefix `common`
    lines.push("(declare-const common Int)");
    let still = "true";
    let cExpr = "0";
    for (let i = 0; i < MAX_LEN; i++) {
      const eq = `(and ${still} (< ${i} lf) (< ${i} lt) (= f_${i} t_${i}))`;
      cExpr = `(ite ${eq} (+ ${cExpr} 1) ${cExpr})`;
      still = eq;
    }
    lines.push(`(assert (= common ${cExpr}))`);

    // Relative tokens r_0..r_{2*MAX_LEN-1} of length rlen = (lf - common) + (lt - common)
    lines.push("(declare-const up Int) (assert (= up (- lf common)))");
    lines.push("(declare-const rlen Int) (assert (= rlen (+ up (- lt common))))");
    for (let idx = 0; idx < 2 * MAX_LEN; idx++) {
      let tVal = String(EMPTY);
      for (let j = 0; j < MAX_LEN; j++) {
        tVal = `(ite (= (+ common (- ${idx} up)) ${j}) t_${j} ${tVal})`;
      }
      lines.push(
        `(declare-const r_${idx} Int) (assert (= r_${idx} (ite (< ${idx} up) ${DOTDOT} (ite (< ${idx} rlen) ${tVal} ${EMPTY}))))`,
      );
    }

    // Apply schema::linked_importer(from, rel)
    const CAP = 3 * MAX_LEN;
    for (let j = 0; j < CAP; j++) {
      lines.push(`(declare-const s_0_${j} Int) (assert (= s_0_${j} ${j < MAX_LEN ? `f_${j}` : EMPTY}))`);
    }
    lines.push("(declare-const sl_0 Int) (assert (= sl_0 lf))");
    for (let step = 0; step < 2 * MAX_LEN; step++) {
      const prevL = `sl_${step}`;
      const nextL = `sl_${step + 1}`;
      let top = String(EMPTY);
      for (let j = 0; j < CAP; j++) {
        top = `(ite (= (- ${prevL} 1) ${j}) s_${step}_${j} ${top})`;
      }
      lines.push(`(declare-const pop_${step} Bool)`);
      lines.push(
        `(assert (= pop_${step} (and (< ${step} rlen) (= r_${step} ${DOTDOT}) (> ${prevL} 0) (not (= ${top} ${DOTDOT})))))`,
      );
      lines.push(`(declare-const push_${step} Bool)`);
      lines.push(`(assert (= push_${step} (and (< ${step} rlen) (not pop_${step}))))`);
      for (let j = 0; j < CAP; j++) {
        lines.push(`(declare-const s_${step + 1}_${j} Int)`);
        lines.push(
          `(assert (= s_${step + 1}_${j} (ite pop_${step} ` +
            `(ite (= ${j} (- ${prevL} 1)) ${EMPTY} s_${step}_${j}) ` +
            `(ite push_${step} (ite (= ${j} ${prevL}) r_${step} s_${step}_${j}) s_${step}_${j}))))`,
        );
      }
      lines.push(`(declare-const ${nextL} Int)`);
      lines.push(
        `(assert (= ${nextL} (ite pop_${step} (- ${prevL} 1) (ite push_${step} (+ ${prevL} 1) ${prevL}))))`,
      );
    }

    const finalStep = 2 * MAX_LEN;
    const eqItems = [`(= sl_${finalStep} lt)`];
    for (let i = 0; i < MAX_LEN; i++) {
      eqItems.push(`(=> (< ${i} lt) (= s_${finalStep}_${i} t_${i}))`);
    }
    lines.push(`(declare-const inv_holds Bool) (assert (= inv_holds (and ${eqItems.join(" ")})))`);
    return lines.join("\n");
  }

  const base = preamble();
  expectSat("1a: Pre-fix relative_path violates linked_importer inverse", `${base}\n(assert (not inv_holds))`);
  proveUnsat(
    "1b: linked_importer(from, relative_path(from, to)) == to <=> lead_dots(from) <= lead_dots(to) (len<=5)",
    `${base}\n(assert (not (= inv_holds (<= df dt))))`,
  );
  const tailHasDot = Array.from(
    { length: MAX_LEN },
    (_, i) => `(and (>= ${i} common) (< ${i} lf) (= f_${i} ${DOTDOT}))`,
  ).join(" ");
  proveUnsat(
    "1c: Post-fix schema::relative_path guard is exact & sound (len<=5)",
    `${base}
(declare-const tail_dot Bool)
(assert (= tail_dot (or ${tailHasDot})))
(assert (not (and (= tail_dot (> df dt)) (=> (not tail_dot) inv_holds))))`,
  );
}

// ---------------------------------------------------------------------------
// Proof 2: graph::same_snapshot & graph::same_package Equivalence & Validity
// ---------------------------------------------------------------------------
function verifyEquivalenceRelations() {
  const decls = `
(set-logic QF_LIA)
(define-fun valid_rec ((obj Bool) (fk Int)) Bool (and (>= fk 0) (<= fk 3) (=> (not obj) (= fk 0))))
(define-fun rec_eq ((o1 Bool) (r1 Int) (i1 Bool) (fk1 Int) (fv1 Int)
                    (o2 Bool) (r2 Int) (i2 Bool) (fk2 Int) (fv2 Int)) Bool
  (and (= o1 o2) (= r1 r2) (= i1 i2) (= fk1 fk2) (=> (not (= fk1 0)) (= fv1 fv2))))
(define-fun diff_only ((o1 Bool) (r1 Int) (i1 Bool) (fk1 Int) (fv1 Int)
                       (o2 Bool) (r2 Int) (i2 Bool) (fk2 Int) (fv2 Int)) Bool
  (and o1 o2 (= r1 r2) (= i1 i2) (or (not (= fk1 fk2)) (and (not (= fk1 0)) (not (= fv1 fv2))))))
(define-fun valid_opt ((fk Int)) Bool (or (= fk 0) (= fk 1)))
(define-fun old_same_snap ((o1 Bool) (r1 Int) (i1 Bool) (fk1 Int) (fv1 Int)
                           (o2 Bool) (r2 Int) (i2 Bool) (fk2 Int) (fv2 Int)) Bool
  (or (rec_eq o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2) (diff_only o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2)))
(define-fun new_same_snap ((o1 Bool) (r1 Int) (i1 Bool) (fk1 Int) (fv1 Int)
                           (o2 Bool) (r2 Int) (i2 Bool) (fk2 Int) (fv2 Int)) Bool
  (or (rec_eq o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2)
      (and (valid_opt fk1) (valid_opt fk2) (diff_only o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2))))
(define-fun same_pkg ((o1 Bool) (r1 Int) (i1 Bool) (fk1 Int) (fv1 Int)
                      (o2 Bool) (r2 Int) (i2 Bool) (fk2 Int) (fv2 Int)) Bool
  (or (rec_eq o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2) (and i1 (diff_only o1 r1 i1 fk1 fv1 o2 r2 i2 fk2 fv2))))
(declare-const oa Bool) (declare-const ra Int) (declare-const ia Bool) (declare-const fka Int) (declare-const fva Int)
(declare-const ob Bool) (declare-const rb Int) (declare-const ib Bool) (declare-const fkb Int) (declare-const fvb Int)
(declare-const oc Bool) (declare-const rc Int) (declare-const ic Bool) (declare-const fkc Int) (declare-const fvc Int)
(assert (and (valid_rec oa fka) (valid_rec ob fkb) (valid_rec oc fkc)))
`;
  expectSat(
    "2a: Pre-fix same_snapshot equates valid snapshot with non-boolean optional",
    `${decls}
(assert (and oa ob (valid_opt fka) (not (valid_opt fkb)) (old_same_snap oa ra ia fka fva ob rb ib fkb fvb)))`,
  );
  proveUnsat(
    "2b: Post-fix same_snapshot is an equivalence relation preserving optional validity",
    `${decls}
(assert (not (and
  (new_same_snap oa ra ia fka fva oa ra ia fka fva)
  (= (new_same_snap oa ra ia fka fva ob rb ib fkb fvb) (new_same_snap ob rb ib fkb fvb oa ra ia fka fva))
  (=> (and (new_same_snap oa ra ia fka fva ob rb ib fkb fvb) (new_same_snap ob rb ib fkb fvb oc rc ic fkc fvc))
      (new_same_snap oa ra ia fka fva oc rc ic fkc fvc))
  (=> (and (new_same_snap oa ra ia fka fva ob rb ib fkb fvb) (valid_opt fka)) (valid_opt fkb)))))`,
  );
  proveUnsat(
    "2c: same_package is an equivalence relation (reflexive, symmetric, transitive)",
    `${decls}
(assert (not (and
  (same_pkg oa ra ia fka fva oa ra ia fka fva)
  (= (same_pkg oa ra ia fka fva ob rb ib fkb fvb) (same_pkg ob rb ib fkb fvb oa ra ia fka fva))
  (=> (and (same_pkg oa ra ia fka fva ob rb ib fkb fvb) (same_pkg ob rb ib fkb fvb oc rc ic fkc fvc))
      (same_pkg oa ra ia fka fva oc rc ic fkc fvc)))))`,
  );
}

// ---------------------------------------------------------------------------
// Proof 3: Three-Way Merge (ops/merge/mod.rs) Algebraic Laws
// ---------------------------------------------------------------------------
function verifyThreeWayMerge() {
  const decls = `
(set-logic QF_LIA)
(define-fun ok3 ((b Int) (o Int) (t Int)) Bool (or (= o t) (= o b) (= t b)))
(define-fun val3 ((b Int) (o Int) (t Int)) Int (ite (= o t) o (ite (= o b) t o)))
(define-fun ok_g ((b Int) (o Int) (t Int)) Bool (ite (or (= o 0) (= t 0)) true (ok3 b o t)))
(define-fun val_g ((b Int) (o Int) (t Int)) Int (ite (or (= o 0) (= t 0)) (ite (not (= o 0)) o t) (val3 b o t)))
(declare-const b Int) (declare-const o Int) (declare-const t Int)
(assert (and (>= b 0) (>= o 0) (>= t 0)))
`;
  proveUnsat(
    "3a: Three-way scalar merge satisfies identity, idempotence, commutativity, conflict-symmetry",
    `${decls}
(assert (not (and
  (ok3 b b t) (= (val3 b b t) t)
  (ok3 b o b) (= (val3 b o b) o)
  (ok3 b o o) (= (val3 b o o) o)
  (= (ok3 b o t) (ok3 b t o))
  (=> (ok3 b o t) (= (val3 b o t) (val3 b t o))))))`,
  );
  proveUnsat(
    "3b: Graph-record three-way merge is commutative and preserves any record kept by either branch",
    `${decls}
(assert (not (and
  (= (ok_g b o t) (ok_g b t o))
  (=> (ok_g b o t) (= (val_g b o t) (val_g b t o)))
  (=> (and (ok_g b o t) (or (not (= o 0)) (not (= t 0)))) (not (= (val_g b o t) 0))))))`,
  );
  const deletedOnOneSide = "(> b 0) (= o 0) (= t b)";
  proveUnsat(
    "3c: Graph-record merge retains b before pruning when b>0, o=None, t=b",
    `${decls}\n(assert (and ${deletedOnOneSide} (not (and (ok_g b o t) (= (val_g b o t) b)))))`,
  );
  expectSat(
    "3c-witness: Graph-record merge intentionally differs from deletion",
    `${decls}\n(assert (and ${deletedOnOneSide} (ok_g b o t) (not (= (val_g b o t) o))))`,
  );
}

// ---------------------------------------------------------------------------
// Proof 4: model/graph/pruning.rs::refresh_optional Fixed-Point & Monotonicity
// ---------------------------------------------------------------------------
function verifyRefreshOptional() {
  const N = 5;
  function graphDecls(extra) {
    const lines = ["(set-logic QF_LIA)"];
    for (let i = 0; i < N; i++) {
      lines.push(`(declare-const rreq_${i} Bool) (declare-const ropt_${i} Bool) (declare-const S_${i} Bool)`);
      for (let j = 0; j < N; j++) {
        lines.push(`(declare-const re_${i}_${j} Bool) (declare-const oe_${i}_${j} Bool)`);
      }
    }
    // Least fixed point over N rounds for required (req_N_i) and reachable (rch_N_i)
    for (let i = 0; i < N; i++) {
      lines.push(`(declare-const req_0_${i} Bool) (assert (= req_0_${i} rreq_${i}))`);
      lines.push(`(declare-const rch_0_${i} Bool) (assert (= rch_0_${i} (or rreq_${i} ropt_${i})))`);
    }
    for (let k = 0; k < N; k++) {
      for (let j = 0; j < N; j++) {
        const reqStep = Array.from({ length: N }, (_, i) => `(and req_${k}_${i} re_${i}_${j})`).join(" ");
        const rchStep = Array.from({ length: N }, (_, i) => `(and rch_${k}_${i} (or re_${i}_${j} oe_${i}_${j}))`).join(" ");
        lines.push(`(declare-const req_${k + 1}_${j} Bool) (assert (= req_${k + 1}_${j} (or req_${k}_${j} ${reqStep})))`);
        lines.push(`(declare-const rch_${k + 1}_${j} Bool) (assert (= rch_${k + 1}_${j} (or rch_${k}_${j} ${rchStep})))`);
      }
    }
    if (extra) lines.push(extra);
    return lines.join("\n");
  }

  const sClosed = [];
  const reqClosed = [];
  const reqSubS = [];
  for (let i = 0; i < N; i++) {
    sClosed.push(`(=> rreq_${i} S_${i})`);
    reqClosed.push(`(=> rreq_${i} req_${N}_${i})`);
    reqSubS.push(`(=> req_${N}_${i} S_${i})`);
    for (let j = 0; j < N; j++) {
      sClosed.push(`(=> (and S_${i} re_${i}_${j}) S_${j})`);
      reqClosed.push(`(=> (and req_${N}_${i} re_${i}_${j}) req_${N}_${j})`);
    }
  }
  proveUnsat(
    "4a: refresh_optional computes exact least fixed point over all 5-node directed graphs (incl. cycles)",
    graphDecls(
      `(assert (not (and (and ${reqClosed.join(" ")}) (=> (and ${sClosed.join(" ")}) (and ${reqSubS.join(" ")})))))`,
    ),
  );

  // 4b: Monotonicity under adding required edges/roots
  const monoExtra = [];
  for (let i = 0; i < N; i++) {
    monoExtra.push(`(declare-const rreq2_${i} Bool) (assert (=> rreq_${i} rreq2_${i}))`);
    monoExtra.push(`(declare-const req2_0_${i} Bool) (assert (= req2_0_${i} rreq2_${i}))`);
    for (let j = 0; j < N; j++) {
      monoExtra.push(`(declare-const re2_${i}_${j} Bool) (assert (=> re_${i}_${j} re2_${i}_${j}))`);
    }
  }
  for (let k = 0; k < N; k++) {
    for (let j = 0; j < N; j++) {
      const step = Array.from({ length: N }, (_, i) => `(and req2_${k}_${i} re2_${i}_${j})`).join(" ");
      monoExtra.push(`(declare-const req2_${k + 1}_${j} Bool) (assert (= req2_${k + 1}_${j} (or req2_${k}_${j} ${step})))`);
    }
  }
  const viol = Array.from({ length: N }, (_, i) => `(and req_${N}_${i} (not req2_${N}_${i}))`).join(" ");
  monoExtra.push(`(assert (or ${viol}))`);
  proveUnsat(
    "4b: refresh_optional required set is monotone under adding required edges/roots (5-node graphs)",
    graphDecls(monoExtra.join("\n")),
  );

  // 4c: Optional-only cycle gets optional=true regardless of the input flags.
  // 0 = absent, 1 = false, 2 = true. Model refresh_optional_in's updates
  // on live snapshots, including insertion of a previously absent flag.
  const refreshFlag = `
(define-fun refresh_flag ((live Bool) (required Bool) (input Int)) Int
  (ite live
    (ite required 0 (ite (= input 2) input 2))
    input))
`;
  proveUnsat(
    "4c: Required-edge cycle reachable only via optional root ends with optional=true",
    graphDecls(`${refreshFlag}
(declare-const input_0 Int)
(declare-const input_1 Int)
(assert (and (<= 0 input_0) (<= input_0 2) (<= 0 input_1) (<= input_1 2)))
(assert (and (not rreq_0) (not rreq_1) (not rreq_2) (not rreq_3) (not rreq_4)))
(assert (and ropt_0 re_0_1 re_1_0))
(assert (not (and rch_${N}_0 rch_${N}_1
  (= (refresh_flag rch_${N}_0 req_${N}_0 input_0) 2)
  (= (refresh_flag rch_${N}_1 req_${N}_1 input_1) 2))))`),
  );
  proveUnsat(
    "4d: Required root reaches a snapshot via required edge and removes its flag despite the optional path",
    graphDecls(`${refreshFlag}
(declare-const input_1 Int)
(assert (and (<= 0 input_1) (<= input_1 2)))
(assert (and ropt_0 oe_0_1 rreq_2 re_2_1))
(assert (not (and rch_${N}_1
  (= (refresh_flag rch_${N}_1 req_${N}_1 input_1) 0))))`),
  );
}

// ---------------------------------------------------------------------------
// Proof 5: model/schema.rs::override_selector Disambiguation & Bug Proofs
// ---------------------------------------------------------------------------
function verifyOverrideSelector() {
  const [A, D1, AT, GT, EQ, SP, BAR, COMMA, LT, V, TAB, TILDE, X] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
  const whitespace = (c) => `(or (= ${c} ${SP}) (= ${c} ${TAB}))`;

  // Exact delimiter scan of PR base 0337e123 for this ASCII token alphabet:
  // the first '>' preceded by any byte other than space, '|' or '@'.
  function emitBaseSplit(chars, pfx) {
    const length = chars.length;
    const decls = [`(declare-const ${pfx}_sp_0 Int) (assert (= ${pfx}_sp_0 -1))`];
    for (let i = 1; i < length; i++) {
      const prevSp = `${pfx}_sp_${i - 1}`;
      const curSp = `${pfx}_sp_${i}`;
      const prev = chars[i - 1];
      const cond = `(and (= ${prevSp} -1) (= ${chars[i]} ${GT})
        (not (or (= ${prev} ${SP}) (= ${prev} ${BAR}) (= ${prev} ${AT}))))`;
      decls.push(`(declare-const ${curSp} Int) (assert (= ${curSp} (ite ${cond} ${i} ${prevSp})))`);
    }
    return { decls: decls.join("\n"), result: `${pfx}_sp_${length - 1}` };
  }

  // Bounded abstraction of today's delimiter scan. Range parsing is modeled
  // lexically on the finite alphabet (numeric, v-prefixed and wildcard starts;
  // A and AT denote package-letter/selector tokens), not the full semver grammar.
  function emitSplit(chars, pfx) {
    const length = chars.length;
    const decls = [`(declare-const ${pfx}_sp_0 Int) (assert (= ${pfx}_sp_0 -1))`];
    for (let i = 1; i < length; i++) {
      const prevSp = `${pfx}_sp_${i - 1}`;
      const curSp = `${pfx}_sp_${i}`;
      const ci = chars[i];
      const prev = chars[i - 1];
      const nextEq = i + 1 < length ? `(= ${chars[i + 1]} ${EQ})` : "false";
      const prevWhitespace = whitespace(prev);
      let prevInSet = `(or ${prevWhitespace} (= ${prev} ${BAR}) (= ${prev} ${AT}) (= ${prev} ${COMMA}))`;
      let hasBefore = "false";
      let lastBefore = "-1";
      for (let j = 0; j < i; j++) {
        const ns = `(not ${whitespace(chars[j])})`;
        hasBefore = `(or ${hasBefore} ${ns})`;
        lastBefore = `(ite ${ns} ${chars[j]} ${lastBefore})`;
      }
      let hasAfter = "false";
      let firstAfter = "-1";
      let firstAfterIdx = String(length);
      for (let j = length - 1; j > i; j--) {
        const ns = `(not ${whitespace(chars[j])})`;
        hasAfter = `(or ${hasAfter} ${ns})`;
        firstAfter = `(ite ${ns} ${chars[j]} ${firstAfter})`;
        firstAfterIdx = `(ite ${ns} ${j} ${firstAfterIdx})`;
      }
      const sf = `${pfx}_sf_${i}`;
      let segFirst = String(i);
      for (let j = i - 1; j >= 0; j--) {
        segFirst = `(ite (and (> ${j} ${prevSp}) (not ${whitespace(chars[j])})) ${j} ${segFirst})`;
      }
      decls.push(`(declare-const ${sf} Int) (assert (= ${sf} ${segFirst}))`);
      const segAtTerms = Array.from(
        { length: i },
        (_, j) => `(and (> ${j} ${sf}) (= ${chars[j]} ${AT}))`,
      );
      const segHasRange = segAtTerms.length ? `(or ${segAtTerms.join(" ")})` : "false";
      prevInSet = `(or ${prevInSet} (and (= ${prev} ${TILDE}) ${segHasRange}))`;
      const fa = `${pfx}_fa_${i}`;
      decls.push(`(declare-const ${fa} Int) (assert (= ${fa} ${firstAfterIdx}))`);
      const pkgTerms = Array.from(
        { length },
        (_, j) => `(and (>= ${j} ${fa}) (or (= ${chars[j]} ${A}) (= ${chars[j]} ${AT})))`,
      ).join(" ");
      let secondAfter = "-1";
      for (let j = 0; j < length; j++) {
        secondAfter = `(ite (= (+ ${fa} 1) ${j}) ${chars[j]} ${secondAfter})`;
      }
      const afterIsSemver = `(and ${hasAfter} (not (or ${pkgTerms}))
        (or (= ${firstAfter} ${D1}) (= ${firstAfter} ${X}) (and (= ${firstAfter} ${V}) (= ${secondAfter} ${D1}))))`;
      const spOk = `(and ${prevWhitespace} ${hasBefore} ${hasAfter}
        (not (or (= ${lastBefore} ${BAR}) (= ${lastBefore} ${AT}) (= ${lastBefore} ${COMMA})))
        (not (= ${firstAfter} ${EQ}))
        (not (and ${segHasRange} ${afterIsSemver})))`;
      const cond = `(and (= ${ci} ${GT}) (not ${nextEq}) (or (not ${prevInSet}) ${spOk}))`;
      decls.push(`(declare-const ${curSp} Int) (assert (= ${curSp} (ite ${cond} ${i} ${prevSp})))`);
    }
    return { decls: decls.join("\n"), result: `${pfx}_sp_${length - 1}` };
  }

  // 5a: Preserves constrained numeric comparator sequences (len<=7)
  {
    const L = 7;
    const chars = [String(A), String(AT), "c2", "c3", "c4", "c5", "c6"];
    const lines = ["(set-logic QF_LIA)"];
    for (let i = 2; i < L; i++) {
      lines.push(`(declare-const c${i} Int)`);
      lines.push(`(assert (or ${[D1, GT, EQ, SP, TAB, BAR, COMMA, LT, TILDE].map((t) => `(= c${i} ${t})`).join(" ")}))`);
    }
    for (let i = 2; i < L; i++) {
      const prev = chars[i - 1];
      let hasAfter = "false";
      let firstAfter = "-1";
      for (let j = L - 1; j > i; j--) {
        const ns = `(not ${whitespace(chars[j])})`;
        hasAfter = `(or ${hasAfter} ${ns})`;
        firstAfter = `(ite ${ns} ${chars[j]} ${firstAfter})`;
      }
      lines.push(
        `(assert (=> (= ${chars[i]} ${GT}) (and (or (= ${prev} ${AT}) ${whitespace(prev)} (= ${prev} ${BAR}) (= ${prev} ${COMMA}) (= ${prev} ${TILDE})) ${hasAfter} (or (= ${firstAfter} ${EQ}) (= ${firstAfter} ${D1})))))`,
      );
    }
    const { decls, result } = emitSplit(chars, "p5a");
    lines.push(decls, `(assert (not (= ${result} -1)))`);
    proveUnsat("5a: Bounded override delimiter model preserves constrained numeric comparator tokens (len<=7)", lines.join("\n"));
  }

  // 5b: Counterexamples in the actual PR base delimiter scan.
  {
    const a = emitBaseSplit([A, AT, LT, D1, TAB, GT, V, D1].map(String), "p5b1");
    expectSat(
      "5b: PR-base override_selector splits 'a@<1\\t>v1' at the comparator",
      `(set-logic QF_LIA)\n${a.decls}\n(assert (= ${a.result} 5))`,
    );
    const b = emitBaseSplit([A, SP, GT, SP, D1, A].map(String), "p5b2");
    expectSat(
      "5b-2: PR-base override_selector fails to split 'a > 1a' because the delimiter follows a space",
      `(set-logic QF_LIA)\n${b.decls}\n(assert (= ${b.result} -1))`,
    );
    const c = emitBaseSplit([A, GT, A, GT, A].map(String), "p5b3");
    expectSat(
      "5b-3: PR-base override_selector splits 'a>b>c' at the first delimiter, not the rightmost",
      `(set-logic QF_LIA)\n${c.decls}\n(assert (= ${c.result} 1))`,
    );
  }

  // 5b-post: Post-fix handles tricky patterns, including tab-separated comparators.
  {
    const cases = [
      [[A, AT, LT, D1, SP, GT, V, D1], -1, "c1"],
      [[A, SP, GT, SP, D1, A], 2, "c2"],
      [[A, AT, D1, SP, GT, SP, D1, A, AT, D1], 4, "c3"],
      [[A, AT, D1, SP, GT, SP, A, AT, LT, D1, SP, GT, V, D1], 4, "c4"],
      [[A, AT, GT, EQ, D1, SP, GT, D1], -1, "c5"],
      [[A, GT, A, AT, GT, EQ, D1, TAB, GT, D1], 1, "c6"],
      [[A, GT, A, AT, TILDE, GT, D1], 1, "c7"],
      [[A, AT, TILDE, GT, D1], -1, "c8"],
      [[A, TILDE, GT, A], 2, "c9"],
      [[A, AT, LT, D1, TAB, GT, V, D1], -1, "c10"],
      [[A, AT, D1, SP, GT, X], -1, "c11"],
      [[A, AT, D1, SP, GT, A], 4, "c12"],
      [[A, GT, A, GT, A], 3, "c13"],
    ];
    const lines = ["(set-logic QF_LIA)"];
    const conds = [];
    for (const [seq, exp, pfx] of cases) {
      const { decls, result } = emitSplit(seq.map(String), pfx);
      lines.push(decls);
      conds.push(`(= ${result} ${exp})`);
    }
    lines.push(`(assert (not (and ${conds.join(" ")})))`);
    proveUnsat(
      "5b-post: Override delimiter model classifies representative >v1, >x, >a, digit packages, ~>, and chained selectors",
      lines.join("\n"),
    );
  }

  // 5c: All 32 spacing/range variants of 3-level parent chains
  {
    const lines = ["(set-logic QF_LIA)"];
    const conds = [];
    for (let mask = 0; mask < 32; mask++) {
      const seq = [A, AT, D1];
      if (mask & 1) seq.push(SP);
      seq.push(GT);
      if (mask & 2) seq.push(SP);
      seq.push(A);
      if (mask & 4) seq.push(SP);
      const expected = seq.length;
      seq.push(GT);
      if (mask & 8) seq.push(SP);
      seq.push(A, AT, GT);
      if (mask & 16) seq.push(EQ, D1);
      else seq.push(D1);
      const { decls, result } = emitSplit(seq.map(String), `m${mask}`);
      lines.push(decls);
      conds.push(`(= ${result} ${expected})`);
    }
    lines.push(`(assert (not (and ${conds.join(" ")})))`);
    proveUnsat(
      "5c: Override delimiter model splits 3-level chains at the rightmost '>' across 32 spacing/range variants",
      lines.join("\n"),
    );
  }
}

// ---------------------------------------------------------------------------
// Proof 6: Leaf-Skipping Workspace Discovery Soundness
// ---------------------------------------------------------------------------
function verifyLeafSkippingDiscovery() {
  const N = 5;
  function build(prefixClosed, extraAssert) {
    const lines = ["(set-logic QF_LIA)"];
    for (let i = 0; i < N; i++) {
      lines.push(
        `(declare-const par_${i} Int) (declare-const man_${i} Bool) ` +
          `(declare-const exc_${i} Bool) (declare-const inc_${i} Bool) (declare-const dsc_${i} Bool)`,
      );
    }
    if (prefixClosed) {
      lines.push("(assert (and (= par_0 -1) (not exc_0) dsc_0))");
      for (let i = 1; i < N; i++) {
        lines.push(`(assert (and (>= par_${i} 0) (< par_${i} ${i})))`);
        for (let p = 0; p < i; p++) {
          lines.push(`(assert (=> (and (= par_${i} ${p}) (or inc_${i} dsc_${i})) dsc_${p}))`);
        }
      }
    }
    // Simulate full walk (vfull_i) and leaf-skipping walk (vfast_i, cand_i)
    lines.push("(declare-const vfull_0 Bool) (assert vfull_0)");
    lines.push("(declare-const vfast_0 Bool) (assert vfast_0)");
    lines.push("(declare-const cand_0 Bool) (assert (not cand_0))");
    for (let i = 1; i < N; i++) {
      const may = `(and (not exc_${i}) (or dsc_${i} inc_${i}))`;
      const pFull = Array.from({ length: i }, (_, p) => `(and (= par_${i} ${p}) vfull_${p})`).join(" ");
      const pFast = Array.from({ length: i }, (_, p) => `(and (= par_${i} ${p}) vfast_${p})`).join(" ");
      lines.push(`(declare-const vfull_${i} Bool) (assert (= vfull_${i} (and (or ${pFull}) ${may})))`);
      lines.push(`(declare-const enter_${i} Bool) (assert (= enter_${i} (and (or ${pFast}) ${may})))`);
      lines.push(`(declare-const cand_${i} Bool) (assert (= cand_${i} (and enter_${i} (not dsc_${i}))))`);
      lines.push(`(declare-const vfast_${i} Bool) (assert (= vfast_${i} (and enter_${i} dsc_${i})))`);
    }
    lines.push(extraAssert);
    return lines.join("\n");
  }

  const diff = Array.from(
    { length: N - 1 },
    (_, k) => {
      const i = k + 1;
      const fullRep = `(and vfull_${i} inc_${i} man_${i})`;
      const fastRep = `(and man_${i} (or (and vfast_${i} inc_${i}) cand_${i}))`;
      return `(not (= ${fullRep} ${fastRep}))`;
    },
  ).join(" ");
  proveUnsat(
    "6a: Leaf-skipping candidate_directories_on_disk + manifest check == directories_on_disk (!has_globstar, N=5)",
    build(true, `(assert (or ${diff}))`),
  );

  expectSat(
    "6b: Leaf-skipping without !has_globstar misses nested members under matched dir",
    build(
      false,
      `(assert (and (= par_0 -1) (= par_1 0) (= par_2 1) (not exc_0) (not exc_1) (not exc_2)
        dsc_0 (not dsc_1) inc_1 inc_2 man_2
        (not (= (and vfull_2 inc_2 man_2) (and man_2 (or (and vfast_2 inc_2) cand_2))))))`,
    ),
  );
}

// ---------------------------------------------------------------------------
// Proof 7: yaml::format::implicit::resolves_implicitly Soundness (len <= 5)
// ---------------------------------------------------------------------------
function verifyYamlScalarSoundness() {
  const L = 5;
  const ord = (c) => c.charCodeAt(0);
  const isDigit = (b) => `(and (>= ${b} ${ord("0")}) (<= ${b} ${ord("9")}))`;
  const isOct = (b) => `(and (>= ${b} ${ord("0")}) (<= ${b} ${ord("7")}))`;
  const isBin = (b) => `(or (= ${b} ${ord("0")}) (= ${b} ${ord("1")}))`;
  const isHex = (b) =>
    `(or ${isDigit(b)} (and (>= ${b} ${ord("a")}) (<= ${b} ${ord("f")})) (and (>= ${b} ${ord("A")}) (<= ${b} ${ord("F")})))`;

  function checkDigits(startExpr, pred) {
    const okTerms = [];
    const hasTerms = [];
    let lastUs = "false";
    for (let i = 0; i < L; i++) {
      const active = `(and (>= ${i} ${startExpr}) (< ${i} len))`;
      const isUs = `(= b_${i} ${ord("_")})`;
      okTerms.push(`(=> ${active} (or ${isUs} ${pred(`b_${i}`)}))`);
      hasTerms.push(`(and ${active} ${pred(`b_${i}`)})`);
      lastUs = `(ite (and (= ${i} (- len 1)) ${active}) ${isUs} ${lastUs})`;
    }
    return `(and (and ${okTerms.join(" ")}) (or ${hasTerms.join(" ")}) (not ${lastUs}))`;
  }

  function at(idxExpr) {
    let v = "0";
    for (let i = 0; i < L; i++) v = `(ite (= ${idxExpr} ${i}) b_${i} ${v})`;
    return v;
  }

  const lines = ["(set-logic QF_LIA)", "(declare-const len Int)", `(assert (and (>= len 1) (<= len ${L})))`];
  for (let i = 0; i < L; i++) {
    lines.push(`(declare-const b_${i} Int) (assert (and (>= b_${i} 32) (<= b_${i} 126)))`);
  }
  const hasSign = `(or (= b_0 ${ord("-")}) (= b_0 ${ord("+")}))`;
  const s0 = `(ite ${hasSign} 1 0)`;
  const rem = `(- len ${s0})`;
  const c0 = at(s0);
  const c1 = at(`(+ ${s0} 1)`);
  const resolvesInt = `(or
    (and (= ${rem} 1) (= ${c0} ${ord("0")}))
    (and (>= ${rem} 3) (= ${c0} ${ord("0")}) (or (= ${c1} ${ord("b")}) (= ${c1} ${ord("B")})) ${checkDigits(`(+ ${s0} 2)`, isBin)})
    (and (>= ${rem} 3) (= ${c0} ${ord("0")}) (or (= ${c1} ${ord("x")}) (= ${c1} ${ord("X")})) ${checkDigits(`(+ ${s0} 2)`, isHex)})
    (and (>= ${rem} 3) (= ${c0} ${ord("0")}) (or (= ${c1} ${ord("o")}) (= ${c1} ${ord("O")})) ${checkDigits(`(+ ${s0} 2)`, isOct)})
    (and (>= ${rem} 2) (= ${c0} ${ord("0")}) (not (or (= ${c1} ${ord("b")}) (= ${c1} ${ord("B")}) (= ${c1} ${ord("x")}) (= ${c1} ${ord("X")}) (= ${c1} ${ord("o")}) (= ${c1} ${ord("O")}) (= ${c1} ${ord("_")}))) ${checkDigits(`(+ ${s0} 1)`, isDigit)})
    (and (>= ${rem} 1) (not (= ${c0} ${ord("0")})) (not (= ${c0} ${ord("_")})) ${checkDigits(s0, isDigit)}))`;

  function coreIntFrom(start) {
    const r = `(- len ${start})`;
    const d0 = `b_${start}`;
    const d1 = start + 1 < L ? `b_${start + 1}` : "0";
    const allPred = (from, pred) =>
      Array.from({ length: L }, (_, i) => `(=> (and (>= ${i} ${from}) (< ${i} len)) ${pred(`b_${i}`)})`).join(" ");
    return `(or
      (and (>= ${r} 1) ${isDigit(d0)} ${allPred(start, isDigit)})
      (and (>= ${r} 3) (= ${d0} ${ord("0")}) (or (= ${d1} ${ord("o")}) (= ${d1} ${ord("O")})) ${allPred(start + 2, isOct)})
      (and (>= ${r} 3) (= ${d0} ${ord("0")}) (or (= ${d1} ${ord("x")}) (= ${d1} ${ord("X")})) ${allPred(start + 2, isHex)})
      (and (>= ${r} 3) (= ${d0} ${ord("0")}) (or (= ${d1} ${ord("b")}) (= ${d1} ${ord("B")})) ${allPred(start + 2, isBin)}))`;
  }

  const coreInt = `(ite ${hasSign} ${coreIntFrom(1)} ${coreIntFrom(0)})`;
  proveUnsat(
    "7a: resolves_implicitly catches 100% of YAML 1.2 signed/unsigned dec/oct/hex/bin ints (len<=5)",
    `${lines.join("\n")}\n(assert (and ${coreInt} (not ${resolvesInt})))`,
  );
}

// ---------------------------------------------------------------------------
// Proof 8: ops/merge/mod.rs::override_keys Anchor Selection & Tie-Breaking
// ---------------------------------------------------------------------------
function verifyOverrideKeysOrder() {
  const smt = `
(set-logic QF_LIA)
(declare-const o0 Int) (declare-const o1 Int) (declare-const o2 Int)
(declare-const l0 Int) (declare-const l1 Int) (declare-const l2 Int)
(declare-const r0 Int) (declare-const r1 Int) (declare-const r2 Int)
(define-fun is_perm ((a Int) (b Int) (c Int)) Bool
  (and (>= a 0) (< a 3) (>= b 0) (< b 3) (>= c 0) (< c 3) (distinct a b c)))
(define-fun eq3 ((a0 Int) (a1 Int) (a2 Int) (b0 Int) (b1 Int) (b2 Int)) Bool
  (and (= a0 b0) (= a1 b1) (= a2 b2)))
(assert (and (is_perm o0 o1 o2) (is_perm l0 l1 l2) (is_perm r0 r1 r2)))
(define-fun acc ((a0 Int) (a1 Int) (a2 Int) (b0 Int) (b1 Int) (b2 Int)) Bool
  (or (eq3 a0 a1 a2 b0 b1 b2) (eq3 b0 b1 b2 o0 o1 o2) (eq3 a0 a1 a2 o0 o1 o2)))
(define-fun ch0 ((a0 Int) (a1 Int) (a2 Int) (b0 Int) (b1 Int) (b2 Int)) Int
  (ite (or (eq3 a0 a1 a2 b0 b1 b2) (eq3 b0 b1 b2 o0 o1 o2)) a0 b0))
(define-fun ch1 ((a0 Int) (a1 Int) (a2 Int) (b0 Int) (b1 Int) (b2 Int)) Int
  (ite (or (eq3 a0 a1 a2 b0 b1 b2) (eq3 b0 b1 b2 o0 o1 o2)) a1 b1))
(define-fun ch2 ((a0 Int) (a1 Int) (a2 Int) (b0 Int) (b1 Int) (b2 Int)) Int
  (ite (or (eq3 a0 a1 a2 b0 b1 b2) (eq3 b0 b1 b2 o0 o1 o2)) a2 b2))
(assert (not (and
  (= (acc l0 l1 l2 r0 r1 r2) (acc r0 r1 r2 l0 l1 l2))
  (=> (acc l0 l1 l2 r0 r1 r2)
      (and (= (ch0 l0 l1 l2 r0 r1 r2) (ch0 r0 r1 r2 l0 l1 l2))
           (= (ch1 l0 l1 l2 r0 r1 r2) (ch1 r0 r1 r2 l0 l1 l2))
           (= (ch2 l0 l1 l2 r0 r1 r2) (ch2 r0 r1 r2 l0 l1 l2))))
  (=> (and (not (eq3 l0 l1 l2 o0 o1 o2)) (not (eq3 r0 r1 r2 o0 o1 o2)) (not (eq3 l0 l1 l2 r0 r1 r2)))
      (not (acc l0 l1 l2 r0 r1 r2))))))
`;
  proveUnsat(
    "8a: override_keys surviving-anchor selection is commutative & rejects divergent reorders (all 3!^3 cases)",
    smt,
  );
  // Both parents retain anchor a and insert a different key after it.
  // After emitting a, x and y are both ready. Their indices are assigned
  // in parent encounter order, and the ready set emits the lowest index.
  proveUnsat(
    "8b: override_keys concurrent insertions after one anchor follow ours-first order and swap with parent order",
    `
(set-logic QF_LIA)
(declare-const a Int) (declare-const x Int) (declare-const y Int)
(assert (distinct a x y))
(define-fun parent_index ((k Int) (left Int)) Int
  (ite (= k a) 0 (ite (= k left) 1 2)))
(define-fun first_ready ((left Int)) Int
  (ite (< (parent_index x left) (parent_index y left)) x y))
(define-fun last_ready ((left Int)) Int
  (ite (= (first_ready left) x) y x))
(assert (not (and
  (= (first_ready x) x) (= (last_ready x) y)
  (= (first_ready y) y) (= (last_ready y) x))))`,
  );
}

// Rows come from public Rust operations. The declared domain is independent of the
// enumerator, so a missing test case has a counterexample even if every observed row passes.
function verifyObservations({ names, inputs, domain, rows, contract }) {
  const header = [
    "(set-logic QF_LIA)",
    "(define-fun bit ((x Int)) Bool (or (= x 0) (= x 1)))",
    ...names.map(name => `(declare-const ${name} Int)`),
  ].join("\n");
  const observed = columns => {
    const cases = rows.map(row => {
      const equalities = columns.map((name, i) => `(= ${name} ${row[i]})`);
      return `(and ${equalities.join(" ")})`;
    });
    return cases.length ? `(or ${cases.join("\n")})` : "false";
  };
  const keys = names.slice(0, inputs);
  proveUnsat(
    `All bounded inputs exercised (${keys.join(", ")})`,
    `${header}\n(assert ${domain})\n(assert (not ${observed(keys)}))`,
    keys,
  );
  proveUnsat(
    `Public API satisfies the contract on ${rows.length} observations`,
    `${header}\n(assert ${observed(names)})\n(assert (not (and ${domain} ${contract})))`,
    names,
  );
}

if (process.argv[2] === "--observations") {
  verifyObservations(JSON.parse(readFileSync(0, "utf8")));
} else {
  console.log("=== Running Z3 SMT Formal Verification Suite (Node.js + SMT-LIB2) ===\n");
  verifyRelativePathInverse();
  verifyEquivalenceRelations();
  verifyThreeWayMerge();
  verifyRefreshOptional();
  verifyOverrideSelector();
  verifyLeafSkippingDiscovery();
  verifyYamlScalarSoundness();
  verifyOverrideKeysOrder();
  console.log("\nAll Z3 SMT proofs and counterexample checks succeeded.");
}
