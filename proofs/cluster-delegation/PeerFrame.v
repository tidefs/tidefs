(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.
(* One consumed endpoint per role, one fixed transcript. sid abstracts the
   identity of an authenticated exporter session AND both setup descriptors;
   equality assumes correct TLS, AEAD and digest verification. A trusted sink
   emits Ready only after its successful post. An ambiguous post emits none.
   Failed connections have no restart transition on this endpoint. *)
Inductive event := PostRecv | Ready (sid:nat) | PostSend (sid:nat) | Timeout.
Record state := St { posted:bool; ready:bool; sends:nat }.
Definition apply sid s e := match e with
 | PostRecv => St true (ready s) (sends s)
 | Ready got => if (got =? sid) && posted s then St true true (sends s) else s
 | PostSend got => if (got =? sid) && ready s && (sends s =? 0) then St (posted s) true 1 else s
 | Timeout => s end.
Definition safe s := (ready s=true -> posted s=true) /\
 (0<sends s -> ready s=true) /\ sends s<=1.
Lemma preserves sid s e : safe s -> safe (apply sid s e).
Proof. destruct s as [p r n],e; unfold apply,safe; simpl; try destruct (_ && _ && _) eqn:E;
 try destruct (_ && _) eqn:C; simpl; intros (H & I & J); repeat split; auto; try lia.
 all: repeat match goal with X: (_ && _)%bool = true |- _ => apply andb_true_iff in X as [? ?] end; auto.
Qed.
Theorem send_at_most_once_after_post sid events :
 safe (fold_left (apply sid) events (St false false 0)).
Proof. assert (forall es s, safe s -> safe (fold_left (apply sid) es s)) as H.
 { induction es; simpl; auto. intros. apply IHes,preserves; assumption. }
 apply H. unfold safe; simpl; intuition lia. Qed.
Theorem wrong_ready_does_not_authorize sid other s : other<>sid ->
 apply sid s (Ready other)=s.
Proof. intros N. apply Nat.eqb_neq in N. unfold apply. rewrite N; reflexivity. Qed.
