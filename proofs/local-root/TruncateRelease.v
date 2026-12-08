(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Require Import RawOnlineWindow.
Import ListNotations.

(* The root selects the image. Publication order is modeled; dependency
   verification, write barriers and the actual retained census are premises. *)
Section Release.
Context {image : Type}.
Variables old truncated : image.
Inductive cutoff := BeforeRoot | RootUncertain | RootVerified.
Definition recovered c := match c with
| BeforeRoot => [old]
| RootUncertain => [old; truncated]
| RootVerified => [truncated]
end.
Definition may_omit (c : cutoff) (held_elsewhere : bool) :=
  match c with RootVerified => negb held_elsewhere | _ => false end.

Theorem no_early_reuse c held :
  may_omit c held = true -> c = RootVerified /\ held = false.
Proof. destruct c, held; cbn; intuition discriminate. Qed.

Theorem stage_refusal_preserves_selected_shrink c held :
  may_omit c held = true -> recovered c = [truncated].
Proof. intros H. apply no_early_reuse in H. now destruct H as [-> _]. Qed.

Definition offer (c : cutoff) held p before after :=
  match c with
  | RootUncertain => 0
  | BeforeRoot => before
  | RootVerified =>
      match p with
      | Uncertain => 0
      | _ => if may_omit c held then selectable_credit p before after else before
      end
  end.

Theorem uncertain_root_fences held p before after :
  offer RootUncertain held p before after = 0.
Proof. reflexivity. Qed.

Theorem uncertain_checkpoint_fences held before after :
  offer RootVerified held Uncertain before after = 0.
Proof. reflexivity. Qed.

Theorem credit_gain_needs_root_and_checkpoint c held p before after :
  before < offer c held p before after ->
  c = RootVerified /\ held = false /\ p = Verified.
Proof. destruct c, held, p; cbn; intros H; try lia; auto. Qed.

Theorem selected_release_funds_exact_replacement held before after pending demand :
  before < pending + demand ->
  pending + demand <= offer RootVerified held Verified before after ->
  held = false /\ pending + demand <= after.
Proof. destruct held; cbn; intuition lia. Qed.
End Release.
