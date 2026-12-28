(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith Lia.
(* A service opportunity is distinct from an outstanding member write.
   The selected queue, not that opportunity, owns unretired entries. *)
Record Service := { queued : option nat; retained : nat }.
Definition offer (s : Service) (dataset : nat) (soft free_manager : bool) :=
  match queued s, soft && free_manager with
  | None, true => Some (Build_Service (Some dataset) (retained s))
  | _, _ => None
  end.
Theorem only_idle_soft s id soft ready t : offer s id soft ready = Some t ->
  queued s = None /\ soft = true /\ ready = true /\
  queued t = Some id /\ retained t = retained s.
Proof. unfold offer. destruct (queued s), soft, ready; simpl; intros; try discriminate.
  inversion H. auto. Qed.
Theorem no_second_credit s id soft ready t : offer s id soft ready = Some t ->
  forall other, offer t other true true = None.
Proof. intros. apply only_idle_soft in H. destruct H as [_ [_ [_ [E _]]]]. unfold offer. rewrite E. auto. Qed.
Theorem failure_not_free s id t : offer s id true true = Some t ->
  retained s = retained t.
Proof. intro H. apply only_idle_soft in H. intuition congruence. Qed.
Print Assumptions only_idle_soft.
Print Assumptions no_second_credit.
Print Assumptions failure_not_free.

Inductive Slot := Free | Queued (dataset : nat) | Observing.
Definition claim (active : bool) (slot : Slot) : option Slot :=
  match active, slot with
  | true, Queued _ | false, Free => Some Observing
  | _, _ => None
  end.
Definition may_defer (hard repair idle : bool) := negb (hard || repair) && idle.

Theorem service_claim_excludes_either_runner active slot next :
  claim active slot = Some next ->
  claim true next = None /\ claim false next = None.
Proof. destruct active, slot; simpl; intro H; try discriminate; inversion H; auto. Qed.

Theorem hard_obligations_are_not_deferred hard repair idle :
  hard || repair = true -> may_defer hard repair idle = false.
Proof. unfold may_defer. intros ->. reflexivity. Qed.

Print Assumptions service_claim_excludes_either_runner.
Print Assumptions hard_obligations_are_not_deferred.

(* The application may drive a tick with a private unlink. The selected
   predecessor still owns its old receipt. No promotion or handoff, even
   through an unbudgeted administrative queue writer, may consume the
   transaction's private difference. Repair is a distinct obligation. *)
Module Undo.
Inductive Decision := Advance | Defer | Refuse.
Definition queue (private required : bool) :=
  if private then if required then Refuse else Defer else Advance.
Theorem private_never_publishes required : queue true required <> Advance.
Proof. destruct required; discriminate. Qed.
Theorem only_idle_yields private required : queue private required = Defer ->
  private = true /\ required = false.
Proof. destruct private, required; simpl; intuition discriminate. Qed.
Theorem after_selection required : queue false required = Advance.
Proof. reflexivity. Qed.
Print Assumptions private_never_publishes.
Print Assumptions only_idle_yields.
Print Assumptions after_selection.
End Undo.
