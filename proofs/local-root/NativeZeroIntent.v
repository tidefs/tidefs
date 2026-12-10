(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import List Arith Bool Lia.
Import ListNotations.

(* A dirty row either replaces the old reference or proves its payload is
   all zero. Clean rows keep exactly their old references. This model takes
   the authenticated row/partition traversal and frame encoding as inputs. *)
Section Edit.
Context {Ref : Type}.
Variables (old : nat -> option Ref) (delta : nat -> option (option Ref)).
Definition fold q := match delta q with None => old q | Some row => row end.
Definition occupied (m : nat -> option Ref) (within : nat -> Prop) :=
  exists q, within q /\ m q <> None.
Definition touched (within : nat -> Prop) := exists q, within q /\ delta q <> None.

Lemma zero_removes_the_row q : delta q = Some None -> fold q = None.
Proof. unfold fold. now intros ->. Qed.
Lemma untouched_row_is_carried q : delta q = None -> fold q = old q.
Proof. unfold fold. now intros ->. Qed.
Lemma clean_child_keeps_occupancy within :
  ~ touched within -> (occupied fold within <-> occupied old within).
Proof.
  unfold touched, occupied, fold. intro H. split;
    intros (q & Q & R); exists q; split; try exact Q;
    destruct (delta q) eqn:E; try exact R; exfalso;
    apply H; exists q; split; congruence.
Qed.
Lemma removed_child_is_empty within :
  (forall q, within q -> fold q = None) -> ~ occupied fold within.
Proof. unfold occupied. intros H (q & Q & R). auto. Qed.

(* Shrinking the top only removes levels from the planned radix walk.
   The new root is charged as the manifest, not as an extra child page. *)
Variable page_of : nat -> nat -> nat.
Lemma rewritten_nonroot_page_is_charged level old_height new_height page :
  level < new_height -> new_height <= old_height ->
  (exists q, delta q <> None /\ page_of level q = page) ->
  level < old_height /\ exists q, delta q <> None /\ page_of level q = page.
Proof. intros L H P; split; [lia|exact P]. Qed.
End Edit.

Lemma flat_or_shrunk_checkpoint_fits charged_data charged_paths data paths slots :
  data <= charged_data -> paths <= charged_paths ->
  3 + charged_data + charged_paths <= slots -> 3 + data + paths <= slots.
Proof. lia. Qed.

Print Assumptions clean_child_keeps_occupancy.
Print Assumptions removed_child_is_empty.
Print Assumptions rewritten_nonroot_page_is_charged.
Print Assumptions flat_or_shrunk_checkpoint_fits.
