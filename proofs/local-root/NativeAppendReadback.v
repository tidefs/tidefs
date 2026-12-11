(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat.
Import ListNotations.

(* The encoder constructs individually authenticated frames before publishing
   any bytes. Transport uses exact positioned I/O and a durable preparation
   barrier. Equality to the complete staged image therefore establishes the
   exact bytes of each frame, including its authentication metadata and stop. *)
Definition accepts (staged observed : list nat) got_read stable witness : Prop :=
  got_read = true /\ stable = true /\ witness = true /\ observed = staged.

Theorem complete_match_preserves_each_frame prefix frame suffix observed r s w :
  accepts (prefix ++ frame ++ suffix) observed r s w ->
  firstn (length frame) (skipn (length prefix) observed) = frame.
Proof.
  intros (_ & _ & _ & ->). rewrite skipn_app, skipn_all, Nat.sub_diag. simpl.
  rewrite firstn_app, firstn_all, Nat.sub_diag, firstn_O, app_nil_r. reflexivity.
Qed.

Theorem differing_or_short_readback_cannot_select staged observed r s w :
  (observed <> staged \/ length observed <> length staged \/ r = false) ->
  ~ accepts staged observed r s w.
Proof. intros H (Hr & _ & _ & Heq). destruct H as [H | [H | H]]; [now apply H | now rewrite Heq in H | congruence]. Qed.

Theorem stable_witness_is_still_required staged observed r s w :
  accepts staged observed r s w -> s = true /\ w = true.
Proof. unfold accepts. intuition. Qed.

Print Assumptions complete_match_preserves_each_frame.
Print Assumptions differing_or_short_readback_cannot_select.
Print Assumptions stable_witness_is_still_required.
