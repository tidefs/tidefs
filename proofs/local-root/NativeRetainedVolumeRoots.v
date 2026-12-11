(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List.
Import ListNotations.

(* Shared immutable graph. A snapshot descriptor has an edge to its
   captured volume root; a clone root has an edge to its shared map.
   Authentication and exact on-media birth validation are assumptions of
   this finite guard, not consequences of the graph model. *)
Section Retained.
  Variable children : nat -> list nat.
  Variables selected predecessor : list nat.
  Variable marked : nat -> bool.
  Variable scan_complete : bool.

  Inductive reachable (roots : list nat) : nat -> Prop :=
  | root_reachable n : In n roots -> reachable roots n
  | child_reachable parent child : reachable roots parent ->
      In child (children parent) -> reachable roots child.

  Definition complete_marks :=
    scan_complete = true ->
       (forall n, In n (selected ++ predecessor) -> marked n = true) /\
       (forall parent child, marked parent = true -> In child (children parent) ->
        marked child = true).

  Definition may_omit (n : nat) (has_exact_pair : bool) :=
    scan_complete && has_exact_pair && negb (marked n).

  Lemma marked_reachable n : complete_marks -> scan_complete = true ->
    reachable (selected ++ predecessor) n -> marked n = true.
  Proof.
    intros M H R. destruct (M H) as [roots edges].
    induction R; [now apply roots | now apply (edges parent)].
  Qed.

  Theorem retained_reachability_excludes_retirement n exact_pair :
    complete_marks -> reachable (selected ++ predecessor) n -> may_omit n exact_pair = false.
  Proof.
    intros M R. unfold may_omit. destruct scan_complete eqn:H; [|reflexivity].
    rewrite (marked_reachable n M H R). now destruct exact_pair.
  Qed.

  Theorem snapshot_captured_root_stays descriptor captured exact_pair :
    complete_marks -> In descriptor selected -> In captured (children descriptor) ->
    may_omit captured exact_pair = false.
  Proof.
    intros M H C. apply (retained_reachability_excludes_retirement _ _ M).
    apply child_reachable with descriptor; [|exact C].
    apply root_reachable, in_or_app. now left.
  Qed.

  Theorem predecessor_clone_shared_chunk_stays clone map chunk exact_pair :
    complete_marks -> In clone predecessor -> In map (children clone) -> In chunk (children map) ->
    may_omit chunk exact_pair = false.
  Proof.
    intros A H M C. apply (retained_reachability_excludes_retirement _ _ A).
    apply child_reachable with map; [|exact C].
    apply child_reachable with clone; [|exact M].
    apply root_reachable, in_or_app. now right.
  Qed.

  Theorem unreadable_or_unsupported_graph_cannot_retire n exact_pair :
    scan_complete = false -> may_omit n exact_pair = false.
  Proof. intro H. unfold may_omit. now rewrite H. Qed.
End Retained.

Print Assumptions retained_reachability_excludes_retirement.
Print Assumptions snapshot_captured_root_stays.
Print Assumptions predecessor_clone_shared_chunk_stays.
Print Assumptions unreadable_or_unsupported_graph_cannot_retire.
