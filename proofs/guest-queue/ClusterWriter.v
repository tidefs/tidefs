(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

(* One already-acquired writer pin. Pending is one synchronous operation, not
   a right to reissue it with a new identity. A committed result has already
   been verified by the shared voter queue before it is exposed to the guest.
   Fenced is external evidence, not a property of socket EOF. *)
Inductive phase := Serving | Active | Draining | ActiveDrain | Faulted |
                   Detached | Fenced | Released.
Inductive event := Admit | Committed | Unresolved | FlushAck | Recall |
                   DropMapping | ConfirmFence | ReleasePin.
Inductive step : phase -> event -> phase -> Prop :=
| admit : step Serving Admit Active
| committed : step Active Committed Serving
| committed_drain : step ActiveDrain Committed Draining
| unresolved : step Active Unresolved Faulted
| unresolved_drain : step ActiveDrain Unresolved Faulted
| flush : step Serving FlushAck Serving
| recall_idle : step Serving Recall Draining
| recall_active : step Active Recall ActiveDrain
| detach_idle : step Serving DropMapping Detached
| detach_drained : step Draining DropMapping Detached
| fenced : step Detached ConfirmFence Fenced
| retire : step Fenced ReleasePin Released.

Inductive history : phase -> list event -> phase -> Prop :=
| empty : forall p, history p [] p
| more : forall p q r e es, step p e q -> history q es r -> history p (e :: es) r.

Lemma flush_requires_settled : forall p q, step p FlushAck q -> p = Serving.
Proof. intros p q H; inversion H; reflexivity. Qed.
Lemma detach_excludes_active : forall p q, step p DropMapping q -> p = Serving \/ p = Draining.
Proof. intros p q H; inversion H; auto. Qed.
Lemma fault_retains_pin : forall es p, history Faulted es p -> p = Faulted.
Proof. intros es p H; inversion H; [reflexivity | match goal with s : step Faulted _ _ |- _ => inversion s end]. Qed.
Lemma release_requires_fenced : forall p q, step p ReleasePin q -> p = Fenced.
Proof. intros p q H; inversion H; reflexivity. Qed.
Lemma fenced_requires_detached : forall p q, step p ConfirmFence q -> p = Detached.
Proof. intros p q H; inversion H; reflexivity. Qed.
Lemma release_terminal : forall es p, history Released es p -> p = Released /\ es = [].
Proof. intros es p H; inversion H; [auto | match goal with s : step Released _ _ |- _ => inversion s end]. Qed.

Definition passed_fence (p : phase) := p = Fenced \/ p = Released.
Lemma inherit_fence : forall p e q,
    step p e q -> passed_fence q -> passed_fence p \/ e = ConfirmFence.
Proof. unfold passed_fence; intros p e q H Q; inversion H; subst;
  destruct Q as [Q|Q]; try discriminate; auto. Qed.
Theorem no_successor_without_fence : forall es p,
    history p es Released -> passed_fence p \/ In ConfirmFence es.
Proof.
  intros es p H. remember Released as q eqn:E in H.
  induction H as [p|p q r e es S H IH]; subst.
  - left; right; reflexivity.
  - specialize (IH eq_refl); destruct IH as [F|F].
    + destruct (inherit_fence _ _ _ S F) as [G|G].
      * left; exact G.
      * right; simpl; left; exact G.
    + right; now apply in_cons.
Qed.
