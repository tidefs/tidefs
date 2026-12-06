(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import ReleaseReceipt.
(* One installed grant and one enrolled principal. Key is the complete bound
   return in ReleaseReceipt; order is the recall index. Ready is supplied only
   by the drained holder gate. Network errors, cancel and pauses are Quiet. *)
Record permit := Permit { key:nat; round:nat; term:nat; config:nat }.
Inductive state := Watching | Holding (p:permit) | Reported (p:permit) (slot:nat).
Inductive input := Quiet | Ready (p:permit) | Ack (k i:nat).
Definition fresh old p := (round old <? round p) && (term old <=? term p) && (config old <=? config p).
Definition step cap hist s e := match s,e with
 | Watching, Ready p => Holding p
 | Holding old, Ready p => if fresh old p then Holding p else s
 | Holding p, Ack k i => if (k =? key p) && (round p <? i) then
     match lookup k (cache cap hist) with
     | Some (_,j) => if i =? j then Reported p i else s | None => s end else s
 | _,_ => s end.
Theorem pause_keeps_permit cap hist s : step cap hist s Quiet=s.
Proof. destruct s; reflexivity. Qed.
Theorem no_ready_no_worker_return cap hist e : (forall p, e<>Ready p) -> step cap hist Watching e=Watching.
Proof. destruct e; simpl; auto. intro H. exfalso; apply (H p); reflexivity. Qed.
Theorem worker_replaces_only_forward cap hist old p new : step cap hist (Holding old) (Ready p)=Holding new ->
 new=old \/ (round old<round new /\ term old<=term new /\ config old<=config new).
Proof. simpl. unfold fresh. destruct (_ && _) eqn:E; intros [= <-]; auto. right.
 apply andb_true_iff in E as [A B]. apply andb_true_iff in A as [I T].
 now apply Nat.ltb_lt in I; apply Nat.leb_le in T,B. Qed.
Theorem worker_ack_exact cap hist p k i q j : step cap hist (Holding p) (Ack k i)=Reported q j ->
 q=p /\ k=key p /\ j=i /\ round p<i /\ In (Returned k i) hist.
Proof. simpl. destruct (_ && _) eqn:E; [|discriminate]. apply andb_true_iff in E as [K R].
 apply Nat.eqb_eq in K. apply Nat.ltb_lt in R. destruct (lookup k (cache cap hist)) as [[x y]|] eqn:H; [|discriminate].
 destruct (Nat.eqb_spec i y); [|discriminate]. intros [= <- <-].
 pose proof (ack_requires_exact_release _ _ _ _ H) as [_ B]. simpl in B; subst; auto. Qed.
Theorem worker_receipt_final cap hist p i es : fold_left (step cap hist) es (Reported p i)=Reported p i.
Proof. induction es; simpl; auto. Qed.
