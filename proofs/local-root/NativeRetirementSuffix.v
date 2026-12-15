(* SPDX-License-Identifier: GPL-2.0-Only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

(* Each view holds exact births. The checked Pool receipt chain supplies
   bounds and equality of the complete non-target authority. A closed
   unchanged view cannot start referring to a newly born object. The
   contents of the view and the correctness of on-media resolution are
   outside this model. *)
Record Anchor := {
  selected : nat;
  siblings : list nat;
  closed : Forall (fun birth => birth <= selected) siblings
}.

Inductive unchanged : Anchor -> Anchor -> Prop :=
| Here : forall s, unchanged s s
| Extend : forall s m n,
    unchanged s m -> selected m < selected n ->
    siblings m = siblings n -> unchanged s n.

Lemma suffix_keeps_same_views : forall s n,
  unchanged s n -> siblings s = siblings n.
Proof. induction 1; congruence. Qed.

Definition may_omit (anchor : Anchor) (nominated : bool) (birth : nat)
    (current predecessor : list nat) : Prop :=
  selected anchor < birth /\ nominated = true /\
  ~ In birth current /\ ~ In birth predecessor.

Theorem unchanged_sibling_cannot_be_omitted : forall s n nominee birth live prev,
  unchanged s n -> In birth (siblings n) -> ~ may_omit s nominee birth live prev.
Proof.
  intros s n nominee birth curr prev History InView Remove.
  rewrite <- (suffix_keeps_same_views s n History) in InView.
  pose proof (closed s) as Closed.
  rewrite Forall_forall in Closed.
  specialize (Closed birth InView). unfold may_omit in Remove. lia.
Qed.

Theorem both_pair_births_strictly_inside : forall s obj proof no np curr prev,
  may_omit s no obj curr prev -> may_omit s np proof curr prev ->
  selected s < obj /\ selected s < proof.
Proof. unfold may_omit; firstorder. Qed.

Theorem selected_and_predecessor_cannot_be_omitted : forall s nominee birth c p,
  In birth (c ++ p) -> ~ may_omit s nominee birth c p.
Proof. intros; rewrite in_app_iff in H; unfold may_omit; tauto. Qed.

(* An absent parent cannot prove any earlier anchor. A changed sibling
   cannot extend the selected suffix either. *)
Definition extend_boundary (chosen : nat) (prior : option nat) (same_view : bool) :=
  match prior, same_view with
  | Some old, true => if old <? chosen then old else chosen
  | _, _ => chosen
  end.

Theorem missing_or_changed_does_not_extend : forall chosen prior same,
  prior = None \/ same = false -> extend_boundary chosen prior same = chosen.
Proof. intros; destruct prior, same; simpl in *; intuition discriminate. Qed.

(* Reservation reopens by selecting the exact current marker. Authenticated
   retained receipts are bounded by its value, not tied to an older marker. *)
Definition selects_ceiling (selected marker : nat) : Prop := selected = marker.

Theorem superseded_ceiling_is_not_selected : forall selected marker,
  marker < selected -> ~ selects_ceiling selected marker.
Proof. unfold selects_ceiling; lia. Qed.
