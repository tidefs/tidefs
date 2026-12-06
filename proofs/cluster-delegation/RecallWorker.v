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

(* One burned scope/grant, newest event first. Disk represents a complete
   authenticated slot in a trusted directory. A crash may lose a pending save:
   only Installed changes disk; reading the slot never recreates a live gate. *)
Inductive local_event := Drained (p:permit) | Installed | Died.
Record local_state := Local { running:bool; ready:option permit; disk:option permit }.
Definition local_step s e := match e with
 | Died => Local false None (disk s)
 | Drained p => if running s then Local true (Some p) (disk s) else s
 | Installed => match ready s with Some p=>Local (running s) (ready s) (Some p) | None=>s end end.
Fixpoint local_run es := match es with nil=>Local true None None | e::tail=>local_step (local_run tail) e end.
Lemma local_provenance es p : let s:=local_run es in
 (ready s=Some p \/ disk s=Some p) -> In (Drained p) es.
Proof. induction es as [|e es IH]; simpl; [intuition discriminate|].
 destruct (local_run es) as [live r d]. destruct e; simpl in *.
 - destruct live; simpl; intuition congruence.
 - destruct r; simpl; intuition.
 - intuition discriminate. Qed.
Theorem recovered_return_requires_drain es p : disk (local_step (local_run es) Died)=Some p -> In (Drained p) es.
Proof. simpl. intro H. apply local_provenance. now right. Qed.
Theorem burned_gate_only_replays es p suffix : disk (local_run es)=Some p ->
 fold_left local_step suffix (local_step (local_run es) Died)=Local false None (Some p).
Proof. simpl. intros ->. induction suffix as [|e suffix IH]; simpl; auto. destruct e; exact IH. Qed.
