(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* The allocation supplies storage for the same ordered CV frontier; the
   caller neither seeds nor restores authority from scratch. This model
   does not verify compression, physical I/O, code generation or stack size. *)
Section Scratch.
Context {Chunk CV Output Digest : Type}.
Variable push : list CV -> Chunk -> list CV.
Variable finish : list CV -> Chunk -> Digest.

Definition select (reserved : bool) (done : list Chunk) (last : Chunk) : option Digest :=
  if reserved then Some (finish (fold_left push done nil) last) else None.

Lemma reserve_keeps_digest done last :
  select true done last = Some (finish (fold_left push done nil) last).
Proof. reflexivity. Qed.

Lemma same_selected_digest_and_decision
    (eq_digest : Digest -> Digest -> bool) expected done last :
  option_map (fun actual => eq_digest actual expected) (select true done last) =
  Some (eq_digest (finish (fold_left push done nil) last) expected).
Proof. reflexivity. Qed.

Lemma reserve_failure_cannot_select done last : select false done last = None.
Proof. reflexivity. Qed.
End Scratch.

Print Assumptions reserve_keeps_digest.
Print Assumptions same_selected_digest_and_decision.
Print Assumptions reserve_failure_cannot_select.
