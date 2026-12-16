(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

(* Proposed handoff for one reserved Pool frontier. The existing member
   selector runs only after the owner collects and verifies the prefix.
   This model assumes exact identities and checked observations; it does
   not prove the wire, syscalls, disk recovery, or Rust implementation. *)
Inductive stage := idle | preparing | checked | selecting | selected | fenced.
Inductive request := post_prefix | collect_prefix (barrier exact_readback : bool) (observed : nat)
                  | post_selector | collect_selector (verified : bool) (observed : nat)
                  | uncertain.

Definition advance (prior : nat) (s : stage) (r : request) : stage :=
  match s, r with
  | idle, post_prefix => preparing
  | preparing, collect_prefix barrier exact_readback observed =>
      if barrier && exact_readback && Nat.eqb prior observed then checked else fenced
  | checked, post_selector => selecting
  | selecting, collect_selector verified observed =>
      if verified && Nat.eqb prior observed then selected else fenced
  | preparing, uncertain | selecting, uncertain => fenced
  | _, _ => s
  end.

Definition can_post_prefix (s : stage) : bool :=
  match s with idle => true | _ => false end.
Definition visible (s : stage) : bool :=
  match s with selected => true | _ => false end.

Theorem no_second_prefix p s : can_post_prefix (advance p s post_prefix) = false.
Proof. now destruct s. Qed.

Theorem prepare_status_is_not_selection p b e seen :
  visible (advance p preparing (collect_prefix b e seen)) = false.
Proof. simpl. now destruct (b && e && Nat.eqb p seen). Qed.

Theorem selector_post_requires_exact_preparation p b e seen :
  advance p (advance p preparing (collect_prefix b e seen)) post_selector = selecting ->
  b = true /\ e = true /\ p = seen.
Proof.
  simpl. destruct (b && e && Nat.eqb p seen) eqn:H; try discriminate.
  apply andb_true_iff in H as [B P].
  apply andb_true_iff in B as [B E].
  apply Nat.eqb_eq in P. auto.
Qed.

Theorem selector_status_requires_current_predecessor p verified seen :
  visible (advance p selecting (collect_selector verified seen)) = true ->
  verified = true /\ p = seen.
Proof.
  simpl. destruct (verified && Nat.eqb p seen) eqn:H; try discriminate.
  apply andb_true_iff in H as [V P]. apply Nat.eqb_eq in P. auto.
Qed.

Theorem fence_survives_late_completion p r : advance p fenced r = fenced.
Proof. now destruct r. Qed.

(* Timeout or disconnect ends the caller's wait, not the physical work.
   These inputs identify local acceptance of custody and terminal worker I/O. *)
Definition claim_held (accepted terminal : bool) : bool := accepted && negb terminal.

Theorem abandoned_reply_keeps_import_claim p r :
  advance p preparing uncertain = fenced /\
  advance p selecting uncertain = fenced /\
  claim_held true false = true /\
  can_post_prefix (advance p fenced r) = false.
Proof. rewrite fence_survives_late_completion. repeat split. Qed.

Print Assumptions no_second_prefix.
Print Assumptions prepare_status_is_not_selection.
Print Assumptions selector_post_requires_exact_preparation.
Print Assumptions selector_status_requires_current_predecessor.
Print Assumptions fence_survives_late_completion.
Print Assumptions abandoned_reply_keeps_import_claim.
