(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lists.List.

Definition target := list nat.

(* The adapter gets these facts under its engine and lookup locks. The
   verified bytes are optional: failure to capture must not refuse unlink. *)
Definition retain_target (unlinked last : bool) (refs : nat) (captured : option target) :=
  if unlinked && last && (0 <? refs) then captured else None.

Inductive engine_reply := Present (bytes : target) | Missing | Error.

Definition read_target (engine : engine_reply) (refs : nat) (exact : bool)
    (retained : option target) : option target :=
  match engine with
  | Present bytes => Some bytes
  | Error => None
  | Missing => if exact && (0 <? refs) then retained else None
  end.

Theorem retention_needs_committed_last_unlink unlinked last refs captured bytes :
  retain_target unlinked last refs captured = Some bytes ->
  unlinked = true /\ last = true /\ 0 < refs /\ captured = Some bytes.
Proof.
  unfold retain_target.
  destruct unlinked, last, refs; cbn; intros H; try discriminate.
  repeat split; try reflexivity; [apply Nat.lt_0_succ | exact H].
Qed.

Theorem missing_inode_returns_exact_capture refs bytes :
  0 < refs -> read_target Missing refs true (Some bytes) = Some bytes.
Proof. destruct refs; [intros H; now apply Nat.lt_irrefl in H | reflexivity]. Qed.

Theorem last_forget_or_other_identity_refuses exact retained :
  read_target Missing 0 exact retained = None /\
  forall refs, read_target Missing refs false retained = None.
Proof. split; [now destruct exact | reflexivity]. Qed.

Theorem authoritative_reply_wins refs exact retained current :
  read_target (Present current) refs exact retained = Some current /\
  read_target Error refs exact retained = None.
Proof. split; reflexivity. Qed.

(* A successfully delivered LOOKUP, SYMLINK, or symlink LINK reply gives
   Linux the same kind of reference. Failed delivery gives none. *)
Definition entry_credit (delivered : bool) (refs : nat) :=
  if delivered then S refs else refs.

Theorem no_credit_for_unsent_entry refs : entry_credit false refs = refs.
Proof. reflexivity. Qed.

Theorem delivered_entry_retains_target captured :
  retain_target true true (entry_credit true 0) captured = captured.
Proof. reflexivity. Qed.

Print Assumptions retention_needs_committed_last_unlink.
Print Assumptions no_credit_for_unsent_entry.
Print Assumptions delivered_entry_retains_target.
Print Assumptions missing_inode_returns_exact_capture.
Print Assumptions last_forget_or_other_identity_refuses.
Print Assumptions authoritative_reply_wins.
