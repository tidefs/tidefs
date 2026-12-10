(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List Strings.String.
Import ListNotations.

Inductive check := Current | Distinct.
Definition checks := [Current; Distinct].
Definition allowed current distinct := forallb (fun c => match c with
 | Current => current | Distinct => distinct end) checks.
Lemma publication_fenced c d : allowed c d = true <-> c=true /\ d=true.
Proof. destruct c,d; simpl; intuition congruence. Qed.

(* One handoff of the continuously registered disk. A request segment can
   choose either side of the swap. 'pins' counts old-side read sections, not
   open block descriptions (those continue to use the current mapping).
   The candidate is admitted by the same full image verifier as the initial
   pack. Treat its trusted digest and fs-verity immutability as premises. *)
Inductive phase := Original | Draining | Releasing | Released | Reused.
Section Move.
Context {A : Type} (wanted : A).
Record state := view { ph : phase; pins : nat; old : A; replica : A }.
Definition visible s := match ph s with Original => old s | _ => replica s end.
Inductive step : state -> state -> Prop :=
| enter n a b : step (view Original n a b) (view Original (S n) a b)
| exit_old p n a b : step (view p (S n) a b) (view p n a b)
| swap n a b current distinct candidate : allowed current distinct = true -> candidate = wanted ->
    step (view Original n a b) (view Draining n a candidate)
| grace a b : step (view Draining 0 a b) (view Releasing 0 a b)
(* After RCU, release pages and complete our exact file put in the worker.
   If our reference was final, Linux completes the file close inline. *)
| release a b : step (view Releasing 0 a b) (view Released 0 a b)
(* Linux may retain an inode longer. This transition requires actual allocation
   by the lower FS after all its other references/names have also gone. *)
| allocate a b replacement : step (view Released 0 a b) (view Reused 0 replacement b).
Definition valid s := visible s = wanted /\ (pins s <> 0 -> old s = wanted) /\
    (ph s <> Original -> ph s <> Draining -> pins s = 0).
Lemma initially_valid b : valid (view Original 0 wanted b).
Proof. repeat split; auto. Qed.
Lemma preserves s t : step s t -> valid s -> valid t.
Proof. intros H. destruct H; unfold valid,visible; simpl; intuition (try discriminate; congruence). Qed.
Inductive reachable : state -> Prop :=
| start b : reachable (view Original 0 wanted b)
| next s t : reachable s -> step s t -> reachable t.
Theorem live_reads s : reachable s -> visible s = wanted /\ (pins s<>0 -> old s=wanted).
Proof. intro H. assert (V:valid s) by (induction H; eauto using initially_valid,preserves).
  destruct V as [W [P _]]; auto. Qed.
Theorem no_reuse_while_reading s : reachable s -> ph s=Reused -> pins s=0.
Proof. intro H. assert (V:valid s) by (induction H; eauto using initially_valid,preserves).
  destruct V as [_ [_ P]]. intro R; apply P; rewrite R; discriminate. Qed.
(* Idle with a successful publication of this job; error/no-job idle is
   outside this model. Grace alone cannot justify a successful completion. *)
Definition success s := match ph s with Released | Reused => true | _ => false end.
Theorem success_after_own_release s : reachable s -> success s = true ->
    pins s = 0 /\ (ph s = Released \/ ph s = Reused).
Proof.
  intro H. assert (V:valid s) by (induction H; eauto using initially_valid,preserves).
  destruct V as [_ [_ P]]. unfold success. destruct (ph s) eqn:E; try discriminate;
    intros _; split; try (apply P; congruence); auto.
Qed.
Theorem grace_alone_cannot_report_success a b : success (view Releasing 0 a b) = false.
Proof. reflexivity. Qed.
(* Constructive progress after the last old request leaves; new-side reads
   cannot increase the old-side grace obligation. No fairness assumption. *)
Theorem can_reuse_after_handoff (b overwritten:A) : reachable (view Reused 0 overwritten wanted).
Proof.
  apply next with (s:=view Released 0 wanted wanted); [|constructor].
  apply next with (s:=view Releasing 0 wanted wanted); [|constructor].
  apply next with (s:=view Draining 0 wanted wanted); [|constructor].
  apply next with (s:=view Draining 1 wanted wanted); [|constructor].
  apply next with (s:=view Original 1 wanted b); [|apply swap with (current:=true)(distinct:=true);reflexivity].
  apply next with (s:=view Original 0 wanted b); constructor.
Qed.
End Move.
Local Open Scope string_scope.
Definition rust c := match c with Current => "current" | Distinct => "distinct" end.
Set Printing Width 1000000.
Redirect "native_move_guard" Eval vm_compute in (concat " && " (map rust checks)).

Print Assumptions success_after_own_release.
Print Assumptions grace_alone_cannot_report_success.
