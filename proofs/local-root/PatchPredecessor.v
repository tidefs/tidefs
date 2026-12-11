(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One Pool owner call. Key includes the scoped dataset and inode/content
   identity. The strict layout lookup observes one immutable authority during
   that call: no relocation, reclamation, new root selection, or lease release
   occurs between its consumers. This is not a cache across operations. *)
Section Rewrite.
Context {Key Layout Plan Credit Placed : Type}.
Variable strict : Key -> option Layout.
Variable plan : Layout -> option Plan.
Variable credit : Layout -> option Credit.
Variable place : Layout -> Plan -> Credit -> option Placed.

Definition bind {A B} (x : option A) (f : A -> option B) :=
  match x with Some a => f a | None => None end.

Definition repeat_read key :=
  bind (strict key) (fun l => bind (plan l) (fun p =>
  bind (strict key) (fun l => bind (credit l) (fun c =>
  bind (strict key) (fun l => place l p c))))).

Definition reuse_layout key :=
  bind (strict key) (fun l => bind (plan l) (fun p =>
  bind (credit l) (fun c => place l p c))).

Theorem one_strict_predecessor_preserves_result key :
  repeat_read key = reuse_layout key.
Proof. unfold repeat_read, reuse_layout; now destruct (strict key). Qed.

Theorem rejected_predecessor_cannot_place key :
  strict key = None -> reuse_layout key = None.
Proof. intros H. unfold reuse_layout. now rewrite H. Qed.

Variable same_key : Key -> Key -> bool.
Hypothesis key_exact : forall a b, same_key a b = true -> a = b.

Definition use_for_writer read_key writer_key :=
  if same_key read_key writer_key then reuse_layout read_key else None.

Theorem writer_accepts_only_its_exact_predecessor a b result :
  use_for_writer a b = Some result -> a = b /\ reuse_layout b = Some result.
Proof.
  unfold use_for_writer. destruct (same_key a b) eqn:E; [|discriminate].
  apply key_exact in E. now subst.
Qed.
End Rewrite.

(* The strict observation and raw-slot admission share the mounted owner.
   Error includes an unreadable or unverifiable receipt. Present includes
   a stored zero-length layout. [no_raw_debt] requires no selected slots,
   no pending deletion, and the admitted single-member retirement path. *)
Inductive predecessor_observation := Absent | Present | Refused.

Definition implicit_empty_predecessor observed empty no_raw_debt : bool :=
  match observed with
  | Absent => andb empty no_raw_debt
  | Present | Refused => false
  end.

Definition receipted_replacement_retires observed empty no_raw_debt receipted :=
  match observed with
  | Refused => false
  | Absent | Present => andb receipted
      (negb (implicit_empty_predecessor observed empty no_raw_debt))
  end.

Theorem implicit_exemption_requires_exact_absence observed empty no_raw_debt :
  implicit_empty_predecessor observed empty no_raw_debt = true ->
  observed = Absent /\ empty = true /\ no_raw_debt = true.
Proof. destruct observed, empty, no_raw_debt; cbn; intros H; try discriminate H; repeat split; reflexivity. Qed.

Theorem exemption_preserves_all_other_retirement observed empty no_raw_debt receipted :
  implicit_empty_predecessor observed empty no_raw_debt = false ->
  receipted_replacement_retires observed empty no_raw_debt receipted =
  match observed with Refused => false | _ => receipted end.
Proof. destruct observed, empty, no_raw_debt, receipted; cbn; intros H; try discriminate H; reflexivity. Qed.

Theorem stored_empty_predecessor_still_retires no_raw_debt :
  receipted_replacement_retires Present true no_raw_debt true = true.
Proof. reflexivity. Qed.
