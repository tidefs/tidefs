(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* A physical address can be used again, but the prior birth cannot alias
   the next one. This model takes exact verified durable extents as inputs;
   it does not infer durability from the order in which writes return. *)
Record extent := Extent { address : nat; birth : nat }.
Definition same_extent a b := (address a =? address b) && (birth a =? birth b).

Lemma same_extent_exact a b : same_extent a b = true <-> a = b.
Proof.
  destruct a, b. unfold same_extent. cbn. rewrite andb_true_iff, !Nat.eqb_eq.
  split; [intros [-> ->] | intros [= -> ->]]; auto.
Qed.

Definition has_extent extents e := existsb (same_extent e) extents.
Lemma has_extent_exact es e : has_extent es e = true <-> In e es.
Proof.
  unfold has_extent. rewrite existsb_exists. split.
  - intros [x [I E]]. apply same_extent_exact in E. now subst.
  - intros I. exists e. now rewrite same_extent_exact.
Qed.

Record root := Root { generation : nat; selected : list extent }.
Record proposal := Proposed {
  parent : nat;
  prerequisites : list extent;
  installed : list extent;
}.

(* One ordered commit may add independent births in any physical order.
   Logical prerequisites not included in this stage are represented by
   required references from the visible predecessor. *)
Definition qualifies old verified candidate :=
  (parent candidate =? generation old) &&
  forallb (has_extent (selected old)) (prerequisites candidate) &&
  forallb (has_extent verified) (installed candidate).

Definition successor old candidate :=
  Root (S (generation old)) (installed candidate ++ selected old).

(* Recovery distinguishes no selector for this proposal from a selector
   naming a successor whose exact dependencies cannot be verified. The
   latter is a refusal, not permission to hide a lost acknowledged root. *)
Definition recover old verified candidate (selector : bool) : option root :=
  if selector then
    if qualifies old verified candidate then Some (successor old candidate) else None
  else Some old.

Theorem unselected_member_bytes_do_not_change_recovery old verified candidate :
  recover old verified candidate false = Some old.
Proof. reflexivity. Qed.

Theorem selected_but_unverified_refuses old verified candidate :
  qualifies old verified candidate = false ->
  recover old verified candidate true = None.
Proof. simpl. now intros ->. Qed.

Theorem selection_requires_current_parent_and_exact_dependencies old observed c :
  qualifies old observed c = true ->
  parent c = generation old /\
  (forall e, In e (prerequisites c) -> In e (selected old)) /\
  (forall e, In e (installed c) -> In e observed).
Proof.
  unfold qualifies; repeat rewrite andb_true_iff. rewrite Nat.eqb_eq, !forallb_forall.
  intros [[P D] V]. split; [exact P|]. split; intros e H;
    apply has_extent_exact; auto.
Qed.

Theorem an_old_birth_does_not_verify_a_replacement slot old_birth new_birth :
  old_birth <> new_birth ->
  has_extent [Extent slot old_birth] (Extent slot new_birth) = false.
Proof.
  intros Different. destruct (has_extent _ _) eqn:E; [|reflexivity].
  apply has_extent_exact in E. simpl in E. destruct E as [I|[]].
  now inversion I.
Qed.

Example later_independent_install_can_publish_first :
  recover (Root 0 []) [Extent 8 2] (Proposed 0 [] [Extent 8 2]) true =
  Some (Root 1 [Extent 8 2]).
Proof. reflexivity. Qed.

Example later_dependent_install_does_not_publish_first :
  recover (Root 0 []) [Extent 8 2] (Proposed 0 [Extent 0 1] [Extent 8 2]) true =
  None.
Proof. reflexivity. Qed.

Example old_parent_cannot_overwrite_a_parallel_publication :
  recover (Root 1 [Extent 8 2]) [Extent 0 1] (Proposed 0 [] [Extent 0 1]) true =
  None.
Proof. reflexivity. Qed.

Print Assumptions unselected_member_bytes_do_not_change_recovery.
Print Assumptions selected_but_unverified_refuses.
Print Assumptions selection_requires_current_parent_and_exact_dependencies.
Print Assumptions an_old_birth_does_not_verify_a_replacement.
