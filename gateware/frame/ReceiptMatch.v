(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Pure Kôika internal function used by the single-slot verifier. Keep the
   implementation independent of the model, comparison proof and testbench. *)
From Koika Require Import TypedSemantics Parsing TypeInference Desugaring.
Import PrimUntyped.
Section Matcher.
Context {reg port : Type}.
Local Notation expr := (uaction unit string string reg port).
Definition match_args : tsig string :=
  [("rx",bits_t 1); ("join",bits_t 1); ("record",bits_t 512);
   ("tag",bits_t 128); ("ticket",bits_t 64); ("binding",bits_t 64); ("digest",bits_t 256)].
Definition match_body : expr := {{
  (rx && join) && (record == (digest ++ binding ++ ticket ++ tag)) }}.
Definition match_call (rx join record tag ticket binding digest:expr) : expr :=
  UInternalCall {| int_name := "receipt_match"; int_argspec := match_args;
                   int_retSig := bits_t 1; int_body := match_body |}
    [rx;join;record;tag;ticket;binding;digest].
(* Boundary of the matcher's live call. Use raw sampled bus and captured
   manifest, not a purported decoded record supplied by the testbench. *)
Definition match_sample (sample join tag ticket binding manifest:expr) : expr :=
  let slice pos width := UUnop (UBits1 (USlice pos width)) in
  match_call (slice 1212 1 sample) join (slice 1213 512 sample)
    tag ticket binding (slice 432 256 manifest).
(* Clear wins over a simultaneous delivery; duplicates leave a set bit set. *)
Definition receipt_next (clear listen seen sample join tag ticket binding manifest:expr) : expr := {{
  if `clear` then Ob~0 else `seen` || (`listen` &&
    `match_sample sample join tag ticket binding manifest`) }}.
End Matcher.
