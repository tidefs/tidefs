(* SPDX-License-Identifier: GPL-2.0-Only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

(* Each number denotes an exact authenticated birth, not an object key.
   Admission establishes a closed graph for a valid sibling view. Its rows
   and the exclusive owner's starting birth boundary do not change. The
   model intentionally does not establish those premises about Rust or I/O. *)
Definition older (first : nat) (view : list nat) : Prop :=
  Forall (fun birth => birth < first) view.

Definition may_omit (first birth : nat) (nominated : bool)
    (current predecessor : list nat) : Prop :=
  first <= birth /\ nominated = true /\
  ~ In birth current /\ ~ In birth predecessor.

Definition retain (omitted : nat -> Prop) (view : list nat) : Prop :=
  forall birth, In birth view -> ~ omitted birth.

Lemma pre_attachment_birth_kept : forall first birth nominated current predecessor,
  birth < first -> ~ may_omit first birth nominated current predecessor.
Proof. unfold may_omit; intros; lia. Qed.

Theorem unchanged_sibling_kept : forall first nominated current predecessor sibling,
  older first sibling ->
  retain (fun birth => may_omit first birth (nominated birth) current predecessor) sibling.
Proof.
  unfold older, retain; intros first nominate current predecessor S Closed birth Found.
  rewrite Forall_forall in Closed. apply pre_attachment_birth_kept, Closed, Found.
Qed.

Theorem selected_volume_views_kept : forall first nominate live previous,
  retain (fun birth => may_omit first birth (nominate birth) live previous) live /\
  retain (fun birth => may_omit first birth (nominate birth) live previous) previous.
Proof. unfold retain, may_omit; firstorder. Qed.

Theorem pair_never_crosses_boundary : forall first payload proof np nr live previous,
  (may_omit first payload np live previous /\ may_omit first proof nr live previous) ->
  first <= payload /\ first <= proof.
Proof. unfold may_omit; firstorder. Qed.

(* The planner stages only in predecessor-free space. A failed cutover can
   select the predecessor until both durable selectors have been read back. *)
Inductive phase := Staging | OneSelector | Settled.
Definition may_reuse p := match p with Settled => True | _ => False end.
Theorem no_early_reuse : forall p, may_reuse p -> p = Settled.
Proof. destruct p; simpl; tauto. Qed.
