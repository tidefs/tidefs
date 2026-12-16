(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool Arith List.
Import ListNotations.

(* Stable record and exclusive launch lock, not the kernel's device state. *)
Inductive record := Missing | Armed | Spent.
Record state := State { disk : record; launcher : bool; admitted : bool }.
Definition initial := State Missing true false.
Inductive event := PersistArm | SpendArm | Admit | Die.
Definition step s e :=
  match e, disk s, launcher s with
  | PersistArm, Missing, true => State Armed true false
  | SpendArm, Armed, true => State Spent true (admitted s)
  | Admit, Spent, true => State Spent true true
  | Die, _, _ => State (disk s) false (admitted s)
  | _, _, _ => s
  end.
Definition reached es := fold_left step es initial.
Definition safe s := admitted s = true -> disk s = Spent.
Lemma invariant s e : safe s -> safe (step s e).
Proof. destruct s as [d l a]; destruct e,d,l; cbn in *; unfold safe in *; cbn in *; auto; discriminate. Qed.
Lemma safe_fold es s : safe s -> safe (fold_left step es s).
Proof. revert s. induction es as [|e es IH]; cbn; auto using invariant. Qed.

(* The RPC checks an authenticated exact row and committed recall. Local
   custody cannot supply either of those facts. *)
Definition recover s authentic exact_row recalled :=
  match disk s with
  | Armed => negb (launcher s) && authentic && exact_row && recalled
  | _ => false
  end.

Theorem unused_recovery_never_had_admission es authentic exact recalled :
  recover (reached es) authentic exact recalled = true ->
  admitted (reached es) = false.
Proof.
  assert (S : safe (reached es)) by (apply safe_fold; unfold safe; discriminate).
  destruct (reached es) as [d l a]; destruct d,a; cbn; try congruence.
  unfold safe in S; cbn in S. discriminate (S eq_refl).
Qed.

Theorem unused_recovery_requires_custody_and_recall s authentic exact recalled :
  recover s authentic exact recalled = true ->
  launcher s = false /\ authentic = true /\ exact = true /\ recalled = true.
Proof.
  destruct s as [[| |] l a]; cbn; try discriminate.
  repeat rewrite andb_true_iff. rewrite negb_true_iff. tauto.
Qed.

Theorem spent_arm_never_reappears es s :
  disk s = Spent -> disk (fold_left step es s) = Spent.
Proof.
  revert s. induction es as [|e es IH]; cbn; auto.
  intros [d l a]; cbn. intros ->. apply IH. now destruct e,l.
Qed.

Example lost_grant_reply_can_recover :
  recover (reached [PersistArm; Die]) true true true = true.
Proof. reflexivity. Qed.

Example possible_device_admission_refuses_even_if_never_used :
  recover (reached [PersistArm; SpendArm; Die]) true true true = false.
Proof. reflexivity. Qed.
