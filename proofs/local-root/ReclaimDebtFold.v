(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* A key maps to the exact effective debt row, not just its membership in
   the queue. A lifetime stands for the authenticated row value. *)
Record Row := row { key : nat; lifetime : nat; framed_bytes : nat }.
Definition Queue := nat -> option Row.

Definition insert (q : Queue) (r : Row) : Queue :=
  fun k => if Nat.eqb k (key r) then Some r else q k.

Definition apply_rows (q : Queue) (rows : list Row) : Queue :=
  fold_left insert rows q.

Record Debt := debt {
  base_birth : nat;
  base : Queue;
  frozen_birth : nat;
  frozen : list Row;
  active : list Row
}.

Definition effective s := apply_rows (apply_rows (base s) (frozen s)) (active s).

Fixpoint charge (rows : list Row) : nat :=
  match rows with [] => 0 | r :: rest => framed_bytes r + charge rest end.

Definition fits slots bytes rows := length rows <= slots /\ charge rows <= bytes.
Definition bounded slots bytes s :=
  fits slots bytes (frozen s) /\ fits slots bytes (active s).

Lemma charge_app front back : charge (front ++ back) = charge front + charge back.
Proof. induction front; cbn; lia. Qed.

(* These relations describe the root after a selection, not permission to
   choose a root. Only the Pool may perform that selection. The captured
   births stand for non-reusable authenticated references under one owner. *)
Inductive Append slots bytes : Debt -> list Row -> Debt -> Prop :=
| append_admitted b q f pending tail extra :
    extra <> [] -> fits slots bytes (tail ++ extra) ->
    Append slots bytes (debt b q f pending tail) extra (debt b q f pending (tail ++ extra)).

Inductive Freeze : Debt -> nat -> Debt -> Prop :=
| freeze_nonempty b q f next rows :
    f <> next -> rows <> [] ->
    Freeze (debt b q f [] rows) next (debt b q next rows []).

(* A job can read less than the entire frozen batch. Installation matches
   the captured base and frozen references and preserves the live suffix.
   New births are allocated by the Pool; this model does not allocate them. *)
Record Capture := capture {
  seen_base : nat;
  seen_frozen : nat
}.

Definition matches captured s :=
  seen_base captured = base_birth s /\ seen_frozen captured = frozen_birth s.

Inductive InstallFold slots bytes : Capture -> Debt -> list Row -> Debt -> Prop :=
| install_prefix b q f front rest tail next_base next_frozen :
    b <> next_base -> f <> next_frozen -> front <> [] -> fits slots bytes front ->
    InstallFold slots bytes (capture b f) (debt b q f (front ++ rest) tail) front
      (debt next_base (apply_rows q front) next_frozen rest tail).

Theorem append_preserves_order slots bytes old added next :
  Append slots bytes old added next ->
  effective next = apply_rows (effective old) added.
Proof. intros H; inversion H; subst. unfold effective, apply_rows; cbn. now rewrite fold_left_app. Qed.

Theorem freeze_preserves_effective_debt old birth next :
  Freeze old birth next -> effective next = effective old.
Proof. intros H; inversion H; reflexivity. Qed.

Theorem install_fold_keeps_newer_rows slots bytes captured live front next :
  InstallFold slots bytes captured live front next ->
  matches captured live /\ active next = active live /\ effective next = effective live.
Proof.
  intros H; inversion H; subst. split; [split; reflexivity|].
  split; [reflexivity|]. unfold effective, apply_rows; cbn. now rewrite fold_left_app.
Qed.

Theorem stale_capture_cannot_install slots bytes captured live front next :
  ~ matches captured live -> ~ InstallFold slots bytes captured live front next.
Proof. intros stale H. apply stale. exact (proj1 (install_fold_keeps_newer_rows _ _ _ _ _ _ H)). Qed.

Theorem admitted_suffix_does_not_invalidate_fold slots bytes cap live front next rows newer :
  InstallFold slots bytes cap live front next -> Append slots bytes live rows newer ->
  exists installed, InstallFold slots bytes cap newer front installed
                 /\ Append slots bytes next rows installed.
Proof.
  intros H F; inversion H; subst. inversion F; subst.
  eexists; split; [econstructor|constructor]; eauto.
Qed.

Theorem append_stays_bounded slots bytes old added next :
  bounded slots bytes old -> Append slots bytes old added next -> bounded slots bytes next.
Proof. intros H A; inversion A; subst. split; [exact (proj1 H)|assumption]. Qed.

Theorem freeze_stays_bounded slots bytes old birth next :
  bounded slots bytes old -> Freeze old birth next -> bounded slots bytes next.
Proof. intros H F; inversion F; subst. split; [exact (proj2 H)|split; cbn; lia]. Qed.

Theorem fold_stays_bounded slots bytes cap live front next :
  bounded slots bytes live -> InstallFold slots bytes cap live front next -> bounded slots bytes next.
Proof.
  unfold bounded, fits. intros [[B R] A] H; inversion H; subst; cbn in *.
  rewrite length_app in B. rewrite charge_app in R. split; [split; lia|exact A].
Qed.

Theorem selected_replay_has_two_batch_bound slots bytes s :
  bounded slots bytes s ->
  length (frozen s ++ active s) <= 2 * slots /\ charge (frozen s ++ active s) <= 2 * bytes.
Proof. unfold bounded, fits. intros [[F G] [A B]]. rewrite length_app, charge_app. split; lia. Qed.

Theorem append_over_active_limit_refuses slots bytes old added next :
  slots < length (active old ++ added) \/ bytes < charge (active old ++ added) ->
  ~ Append slots bytes old added next.
Proof. intros over A. inversion A; subst. unfold fits in *. cbn in over. lia. Qed.

(* The initial retirement path takes no deletion shortcut through the
   overlay. If either batch mentions this key, first fold those rows. This
   excludes resurrection of an older value after removing the latest one. *)
Definition without (q : Queue) k : Queue := fun i => if Nat.eqb i k then None else q i.

Section Retirement.
  Variable retired_or_absent : Row -> Prop.

  Inductive Retire : Debt -> Row -> Debt -> Prop :=
  | retire_exact b q f pending tail r next_base :
      b <> next_base -> q (key r) = Some r -> retired_or_absent r ->
      Forall (fun other => key other <> key r) (pending ++ tail) ->
      Retire (debt b q f pending tail) r
             (debt next_base (without q (key r)) f pending tail).

  Lemma apply_other_keys q k rows :
    Forall (fun other => key other <> k) rows -> apply_rows q rows k = q k.
  Proof.
    unfold apply_rows. intro H. induction H in q |- *; cbn; [reflexivity|].
    rewrite IHForall. unfold insert. apply Nat.eqb_neq in H as E.
    now rewrite Nat.eqb_sym, E.
  Qed.

  Lemma apply_rows_agree_at q q' k rows :
    q k = q' k -> apply_rows q rows k = apply_rows q' rows k.
  Proof.
    unfold apply_rows. induction rows in q, q' |- *; cbn; intros E; auto.
    apply IHrows. unfold insert. now destruct (Nat.eqb k (key a)).
  Qed.

  Theorem retire_removes_only_the_current_exact_lifetime old r next :
    Retire old r next -> retired_or_absent r /\ effective old (key r) = Some r
    /\ effective next (key r) = None
    /\ (forall i, i <> key r -> effective next i = effective old i).
  Proof.
    intros H; inversion H; subst.
    change (retired_or_absent r /\ apply_rows (apply_rows q pending) tail (key r) = Some r
      /\ apply_rows (apply_rows (without q (key r)) pending) tail (key r) = None
      /\ (forall i, i <> key r ->
           apply_rows (apply_rows (without q (key r)) pending) tail i =
           apply_rows (apply_rows q pending) tail i)).
    match goal with W : Forall _ (_ ++ _) |- _ => apply Forall_app in W; destruct W as [P T] end.
    repeat split; try assumption.
    - now rewrite (apply_other_keys _ _ _ T), (apply_other_keys _ _ _ P).
    - rewrite (apply_other_keys _ _ _ T), (apply_other_keys _ _ _ P).
      unfold without. now rewrite Nat.eqb_refl.
    - intros i E. apply apply_rows_agree_at, apply_rows_agree_at.
      unfold without. now apply Nat.eqb_neq in E; rewrite E.
  Qed.
End Retirement.

(* A verified component includes exact bytes, identity and internal order.
   These bits come from media verification, not the live in-memory index. *)
Record Verified := checked { base_ok : bool; frozen_ok : bool; active_ok : bool }.

Definition recover_selected selected proof :=
  if base_ok proof && frozen_ok proof && active_ok proof then Some (effective selected) else None.

Definition reopen old prepared (selected : bool) old_proof prepared_proof :=
  if selected then recover_selected prepared prepared_proof else recover_selected old old_proof.

Theorem unselected_fold_cannot_replace_debt old prepared old_proof prepared_proof :
  reopen old prepared false old_proof prepared_proof = recover_selected old old_proof.
Proof. reflexivity. Qed.

Theorem selected_bad_dependency_does_not_fall_back old prepared old_proof proof :
  base_ok proof = false \/ frozen_ok proof = false \/ active_ok proof = false ->
  reopen old prepared true old_proof proof = None.
Proof. destruct proof as [[] [] []]; cbn; intuition discriminate. Qed.

Theorem exact_selected_fold_recovers_live_debt slots bytes cap live front next :
  InstallFold slots bytes cap live front next ->
  recover_selected next (checked true true true) = Some (effective live).
Proof.
  intro H. change (Some (effective next) = Some (effective live)).
  now rewrite (proj2 (proj2 (install_fold_keeps_newer_rows _ _ _ _ _ _ H))).
Qed.

(* The transition selects format and authority together. The old reader
   cannot continue from the former root after the selector advances. *)
Definition recover_transition supports_debt selected old_birth (q : Queue) proof :=
  if selected : bool then
    if supports_debt : bool then recover_selected (debt old_birth q 0 [] []) proof else None
  else if base_ok proof then Some q else None.

Theorem verified_transition_preserves_exact_queue selected old_birth q :
  recover_transition true selected old_birth q (checked true true true) = Some q.
Proof. now destruct selected. Qed.

Theorem selected_transition_refuses_incompatible_reader old_birth q proof :
  recover_transition false true old_birth q proof = None.
Proof. reflexivity. Qed.

Theorem selected_transition_refuses_damaged_base old_birth q frozen active :
  recover_transition true true old_birth q (checked false frozen active) = None.
Proof. reflexivity. Qed.

Print Assumptions append_preserves_order.
Print Assumptions freeze_preserves_effective_debt.
Print Assumptions install_fold_keeps_newer_rows.
Print Assumptions stale_capture_cannot_install.
Print Assumptions admitted_suffix_does_not_invalidate_fold.
Print Assumptions append_stays_bounded.
Print Assumptions freeze_stays_bounded.
Print Assumptions fold_stays_bounded.
Print Assumptions selected_replay_has_two_batch_bound.
Print Assumptions append_over_active_limit_refuses.
Print Assumptions retire_removes_only_the_current_exact_lifetime.
Print Assumptions unselected_fold_cannot_replace_debt.
Print Assumptions selected_bad_dependency_does_not_fall_back.
Print Assumptions exact_selected_fold_recovers_live_debt.
Print Assumptions verified_transition_preserves_exact_queue.
Print Assumptions selected_transition_refuses_incompatible_reader.
Print Assumptions selected_transition_refuses_damaged_base.
