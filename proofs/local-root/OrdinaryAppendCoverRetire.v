(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require Import OrdinaryAppendCoverRead.
Import ListNotations.

(* The cover reader supplies the authenticated view of the selected root.
   These abstract identities refer to an open member under one live claim,
   the selected member span/receipt/prefix and the exact named filesystem.
   This model assumes observed identity equality and truthful syncs. *)
Record Handoff := {
  claim : nat; member : nat; span : nat; receipt : nat;
  dataset : nat; prefix : nat; frontier : nat
}.

Definition matches (checked current : Handoff) : bool :=
  (claim checked =? claim current) && (member checked =? member current)
  && (span checked =? span current) && (receipt checked =? receipt current)
  && (dataset checked =? dataset current) && (prefix checked =? prefix current)
  && (frontier checked =? frontier current).

Inductive Effect := SelectClear | RetireHead | RetireChildren | ActivateLabels.
Definition plan (checked current : Handoff) (view : option View)
  live_writable_claim writable_dataset settled zero_stop funded : list Effect :=
  if live_writable_claim && writable_dataset && settled && zero_stop && funded
     && matches checked current then
    match view with
    | Some ReadInstalled => [SelectClear; RetireHead; RetireChildren; ActivateLabels]
    | _ => []
    end
  else [].

Theorem matches_exact checked current : matches checked current = true -> checked = current.
Proof.
  destruct checked, current. unfold matches; simpl. intros H.
  repeat rewrite andb_true_iff in H.
  destruct H as [[[[[[A B] C] D] E] F] G].
  apply Nat.eqb_eq in A, B, C, D, E, F, G. now subst.
Qed.

Theorem no_effect_without_current_installed_cover checked current view held writable settled stop funded :
  plan checked current view held writable settled stop funded <> [] ->
  checked = current /\ view = Some ReadInstalled /\ held = true /\ writable = true /\
  settled = true /\ stop = true /\ funded = true.
Proof.
  unfold plan. destruct (held && writable && settled && stop && funded && matches checked current) eqn:H;
    try contradiction.
  destruct view as [[]|]; try contradiction. intros _.
  repeat rewrite andb_true_iff in H. destruct H as [[[[[A B] C] D] E] F].
  apply matches_exact in F. now subst.
Qed.

Inductive Phase := Selected | Unbound | HeadRetired | ChildrenRetired | Activated.

(* Effects take place in order and each successor consumes the preceding
   durable observation. No continuation permission is saved on a cut. *)
Definition seal (phase : Phase) (effect : Effect) : option Phase :=
  match phase, effect with
  | Selected, SelectClear => Some Unbound
  | Unbound, RetireHead => Some HeadRetired
  | HeadRetired, RetireChildren => Some ChildrenRetired
  | ChildrenRetired, ActivateLabels => Some Activated
  | _, _ => None
  end.

Definition cut (phase : Phase) : Phase * bool := (phase, false).

Theorem active_prefix_keeps_rows effect next :
  seal Selected effect = Some next -> effect = SelectClear /\ next = Unbound.
Proof. destruct effect; simpl; try discriminate. intros H; inversion H; auto. Qed.

Theorem retirement_needs_unbound_head phase next :
  seal phase RetireChildren = Some next -> phase = HeadRetired.
Proof. now destruct phase. Qed.

Theorem labels_require_finished_retirement phase next :
  seal phase ActivateLabels = Some next -> phase = ChildrenRetired.
Proof. now destruct phase. Qed.

Theorem no_cut_preserves_permission phase : snd (cut phase) = false.
Proof. reflexivity. Qed.

Print Assumptions no_effect_without_current_installed_cover.
Print Assumptions active_prefix_keeps_rows.
Print Assumptions retirement_needs_unbound_head.
Print Assumptions labels_require_finished_retirement.
Print Assumptions no_cut_preserves_permission.

(* The clear has no new receipt and stages no new graph. The three roles
   here are the first normal, the other normal and the witness. A restart
   rechecks the exact mate bytes and the named coverage. It never uses an
   older graph or a forward head as the selected filesystem. *)
Inductive ClearCopies := AllBound | WitnessClear | FirstNormalClear | AllClear | OtherCopies.
Inductive Resume := Clear | SettleBoundThenClear | SettleUnbound.

Definition recover_clear (copies : ClearCopies) (view : option View)
  exact_clear_same_receipt live_writable_claim frontier_funded : option Resume :=
  if exact_clear_same_receipt && live_writable_claim && frontier_funded then
    match view, copies with
    | Some ReadInstalled, AllBound => Some Clear
    | Some ReadInstalled, WitnessClear => Some SettleBoundThenClear
    | Some ReadInstalled, FirstNormalClear => Some SettleUnbound
    | _, _ => None
    end
  else None.

Definition clear_successor (copies : ClearCopies) (resume : Resume) : option ClearCopies :=
  match copies, resume with
  | AllBound, Clear => Some WitnessClear
  | WitnessClear, SettleBoundThenClear => Some AllBound
  | FirstNormalClear, SettleUnbound => Some AllClear
  | _, _ => None
  end.

Theorem interrupted_clear_needs_verified_same_cover copies view exact held funded act :
  recover_clear copies view exact held funded = Some act ->
  view = Some ReadInstalled /\ exact = true /\ held = true /\ funded = true.
Proof.
  unfold recover_clear. destruct (exact && held && funded) eqn:H; try discriminate.
  destruct view as [[]|]; destruct copies; try discriminate;
    repeat rewrite andb_true_iff in H; destruct H as [[A B] C]; now subst.
Qed.

Theorem witness_does_not_authorize_retirement resume copies :
  clear_successor WitnessClear resume = Some copies ->
  resume = SettleBoundThenClear /\ copies = AllBound.
Proof. now destruct resume; simpl; intros H; inversion H. Qed.

Theorem one_normal_clear_preserves_selected_choice resume copies :
  clear_successor FirstNormalClear resume = Some copies ->
  resume = SettleUnbound /\ copies = AllClear.
Proof. now destruct resume; simpl; intros H; inversion H. Qed.

(* Once all copies are unbound, neither a surviving head nor partially
   retired children can reintroduce replay authority. Normal writer
   admission is still independent of this step. *)
Definition resumes_bound_prefix (copies : ClearCopies) : bool :=
  match copies with AllBound | WitnessClear => true | _ => false end.

Theorem retired_prefix_cannot_be_replayed resume :
  clear_successor FirstNormalClear resume = Some AllClear ->
  resumes_bound_prefix AllClear = false.
Proof. reflexivity. Qed.

Print Assumptions interrupted_clear_needs_verified_same_cover.
Print Assumptions witness_does_not_authorize_retirement.
Print Assumptions one_normal_clear_preserves_selected_choice.
Print Assumptions retired_prefix_cannot_be_replayed.
