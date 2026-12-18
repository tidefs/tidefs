(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* The provider may transfer the already authorized range and release
   custody. Only the owner barrier, exact readback and publication can
   select the candidate. A lost result fences the old owner, but cannot
   release the import claim held by the provider. *)
Inductive phase := Queued | Transferred | Collected | Durable | Verified | Selected | Failed.
Definition state := (phase * bool)%type.

Inductive step : state -> state -> Prop :=
| transfer : step (Queued, true) (Transferred, true)
| terminal : step (Transferred, true) (Collected, false)
| barrier : step (Collected, false) (Durable, false)
| check_exact : step (Durable, false) (Verified, false)
| publish : step (Verified, false) (Selected, false)
| uncertain p held : p <> Selected -> step (p, held) (Failed, held)
| drain : step (Failed, true) (Failed, false).

Inductive path : state -> list state -> state -> Prop :=
| stop s : path s [] s
| next s t xs u : step s t -> path t xs u -> path s (s :: xs) u.

Lemma after_failure_cannot_select held xs s :
  path (Failed, held) xs s -> fst s = Failed.
Proof.
  intros H. remember (Failed, held) as start. revert held Heqstart.
  induction H; intros h Eq; subst.
  - reflexivity.
  - inversion H; subst; eauto.
Qed.

Lemma a_selection_requires_checked_durable_data s xs :
  path s xs (Selected, false) -> fst s <> Selected -> In (Verified, false) xs.
Proof.
  intros H. remember (Selected, false) as goal. revert Heqgoal.
  induction H; intros Eq Not; subst.
  - contradiction Not. reflexivity.
  - destruct (fst t) eqn:Ht; try (right; apply IHpath; [reflexivity| congruence]).
    destruct t as [p held]; simpl in Ht; subst p.
    inversion H; subst; simpl; auto.
Qed.

Definition may_reimport (s : state) := snd s = false.
Lemma fencing_with_unfinished_transfer_does_not_release_import :
  step (Transferred, true) (Failed, true) /\ ~ may_reimport (Failed, true).
Proof. split; [apply uncertain; discriminate | discriminate]. Qed.
