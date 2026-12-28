(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* Nominations carry no durable authority. Geometry is a read-only
   query; `checked` is the exact current Pool placement predicate. A
   rejected nomination may be retained by replanning, never omitted
   without the same receipt and hold checks. Selector I/O is trusted. *)
Section Projection.
  Context {K Stamp : Type}.
  Variable kept : K -> Prop.
  Variable checked : Stamp -> K -> Prop.

  Definition permits (now : Stamp) (omitted : list K) :=
    Forall (fun k => ~ kept k /\ checked now k) omitted.

  Inductive install (now : Stamp) : option (Stamp * list K) -> Prop :=
  | install_verified : forall keys, permits now keys -> install now (Some (now, keys)).

  Theorem refused_geometry_cannot_install now : ~ install now None.
  Proof. intro H; inversion H. Qed.

  Theorem install_requires_exact_current_pair now observed keys key :
    install now (Some (observed, keys)) -> In key keys ->
    observed = now /\ ~ kept key /\ checked now key.
  Proof.
    intros H member. inversion H as [witness verified]; subst. split; [reflexivity |].
    now apply Forall_forall with (x := key) in verified.
  Qed.

  Theorem subset_retry_retains_obligations now previously_checked retry :
    permits now previously_checked ->
    (forall key, In key retry -> In key previously_checked) -> permits now retry.
  Proof.
    unfold permits. rewrite !Forall_forall. firstorder.
  Qed.
  Variable no_side_effects : K -> Prop.

  (* The caller may decline a tentative omission after seeing the exact
     checked payload. Missing pairs are admitted only by the Pool's absence
     check, and do not have a payload to classify. *)
  Definition admitted now keys :=
    permits now keys /\ Forall no_side_effects keys.

  Theorem refused_payload_cannot_be_omitted now selected key :
    admitted now selected -> ~ no_side_effects key -> ~ In key selected.
  Proof.
    intros [_ H] refused member. apply refused.
    now apply Forall_forall with (x := key) in H.
  Qed.

  Theorem authenticated_payload_subset_is_admissible now selected retry :
    admitted now selected ->
    (forall key, In key retry -> In key selected) -> admitted now retry.
  Proof.
    intros [P H] subset. split.
    - eapply subset_retry_retains_obligations; eassumption.
    - rewrite Forall_forall in *. firstorder.
  Qed.
End Projection.

(* The same cut is consumed by inline and detached selection. Matching
   geometry alone cannot replace the original settled authority. *)
Record Predecessor := {
  import_id : nat;
  selector_id : nat;
  frontier_id : nat;
  receipt_id : nat;
  pin_epoch : nat;
}.

Definition can_adopt (quoted live : Predecessor) (settled mate : bool) :=
  quoted = live /\ settled = true /\ mate = true.

Theorem same_geometry_cannot_replace_pin_authority q p s m :
  pin_epoch q <> pin_epoch p -> ~ can_adopt q p s m.
Proof. intros changed [E _]. subst. contradiction. Qed.

Theorem a_draft_never_adopts q p m : ~ can_adopt q p false m.
Proof. intros [_ [E _]]. discriminate E. Qed.
