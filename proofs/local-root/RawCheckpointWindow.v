(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Import ListNotations.

(* Addresses are byte positions. A reservation covers the staged descriptor,
   exact inventory and the entire writable window. The predecessor needs its
   selected metadata, replay prefix and stop header, and every held record.
   Payload authentication and selector/media ordering are caller obligations. *)
Record extent := { first : nat; limit : nat }.
Definition covers e x := first e <= x < limit e.
Definition disjoint e f := limit e <= first f \/ limit f <= first e.
Definition avoids (es : list extent) destination :=
  Forall (disjoint destination) es.

Theorem reserve_preserves_predecessor held destination x :
  avoids held destination -> covers destination x ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros A D [old [I O]]. apply Forall_forall with (x:=old) in A; auto.
  unfold covers in *. unfold disjoint in A. lia.
Qed.

Definition replayable (epoch next observed_epoch observed_birth : nat) :=
  observed_epoch = epoch /\ observed_birth = next.

Theorem aborted_or_replaced_window_is_not_replayed epoch prior next birth :
  prior < epoch -> ~ replayable epoch next prior birth.
Proof. unfold replayable. lia. Qed.

Inductive cut := Staged | FirstCopy | BothCopies.
Definition old_possible c := match c with Staged | FirstCopy => True | BothCopies => False end.
Definition overwrite_enabled c := c = BothCopies.

Theorem either_checkpoint_safe_at_handoff held destination c x :
  avoids held destination ->
  (covers destination x \/ overwrite_enabled c) -> old_possible c ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros D [Inside|Both] Old.
  - now apply (reserve_preserves_predecessor held destination x).
  - unfold overwrite_enabled in Both. subst c. contradiction.
Qed.

(* During recovery each accepted link must name the preceding physical span.
   Authentication and the mapping from bytes to these observations are the
   codec's obligations. Only after reaching genesis can the carrier expose
   records from the serial chain. *)
Definition serial_link (older next newer : nat) := older < next /\ next = newer.

Theorem next_older_span_strictly_precedes newer next older :
  serial_link older next newer -> older < newer.
Proof. unfold serial_link; lia. Qed.

Definition select_split_tip (old chosen parent : nat) :=
  andb (Nat.eqb (S old) chosen) (Nat.eqb parent old).

Theorem cannot_cross_a_gap_or_other_parent old chosen parent :
  select_split_tip old chosen parent = true -> chosen = S old /\ parent = old.
Proof.
  unfold select_split_tip. intros H. apply Bool.andb_true_iff in H as [A B].
  apply Nat.eqb_eq in A. apply Nat.eqb_eq in B. auto.
Qed.

Print Assumptions next_older_span_strictly_precedes.
Print Assumptions cannot_cross_a_gap_or_other_parent.
