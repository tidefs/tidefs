(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* Abstract the two fixed positions in submission order, not inode or
   worker order. Preparation changes no Pool state. A successful owner
   sync records one admission. Cancellation here is pre-admission. *)
Inductive phase := Preparing | Ready | Admitted | Selected | Cancelled.
Inductive event := PrepareHead | PrepareTail | AdmitHead | AdmitTail
                 | SyncHead | SyncTail | CancelTail.
Definition pair := (phase * phase)%type.

Definition step (p : pair) (e : event) : pair :=
  match p, e with
  | (Preparing, t), PrepareHead => (Ready, t)
  | (h, Preparing), PrepareTail => (h, Ready)
  | (Ready, t), AdmitHead => (Admitted, t)
  | (Selected, Ready), AdmitTail => (Selected, Admitted)
  | (Admitted, t), SyncHead => (Selected, t)
  | (Selected, Admitted), SyncTail => (Selected, Selected)
  | (h, Preparing), CancelTail | (h, Ready), CancelTail => (h, Cancelled)
  | _, _ => p
  end.

Definition run p es := fold_left step es p.
Definition ordered (p : pair) :=
  snd p = Admitted \/ snd p = Selected -> fst p = Selected.

Lemma step_ordered p e : ordered p -> ordered (step p e).
Proof. destruct p as [h t], h, t, e; cbv [ordered step fst snd]; intuition discriminate. Qed.

Theorem no_later_admission_before_selection es : ordered (run (Preparing, Preparing) es).
Proof.
  assert (forall events p, ordered p -> ordered (run p events)) as keep.
  { induction events as [|e events IH]; intros p H; [exact H|].
    simpl. apply IH, step_ordered, H. }
  apply keep. cbv [ordered fst snd]. intuition discriminate.
Qed.

Lemma step_cancelled h e : snd (step (h, Cancelled) e) = Cancelled.
Proof. destruct h, e; reflexivity. Qed.

Theorem cancelled_tail_cannot_enter h es : snd (run (h, Cancelled) es) = Cancelled.
Proof.
  assert (forall events p, snd p = Cancelled -> snd (run p events) = Cancelled) as keep.
  { induction events as [|e events IH]; intros [hd tl] H; [exact H|].
    simpl in H. subst tl. change (snd (run (step (hd, Cancelled) e) events) = Cancelled).
    apply IH, step_cancelled. }
  apply keep. reflexivity.
Qed.

Theorem late_ready_can_follow_exact_selected_prefix :
  run (Preparing, Preparing) [PrepareTail; PrepareHead; AdmitHead] = (Admitted, Ready) /\
  run (Preparing, Preparing) [PrepareTail; PrepareHead; AdmitHead; SyncHead] = (Selected, Ready).
Proof. split; reflexivity. Qed.

Print Assumptions no_later_admission_before_selection.
Print Assumptions cancelled_tail_cannot_enter.
Print Assumptions late_ready_can_follow_exact_selected_prefix.
