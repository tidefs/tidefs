(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import ReleaseReceipt.
Require WriterWait.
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

(* One live holder, one nonempty slot, serialized saves. The first result
   component is the newest rename visible to this process; the second is the
   caller's success bit. Neither is a prediction about a power cut. *)
Definition same_permit (p q:permit) : {p=q}+{p<>q}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Definition save_attempt (serial_of:permit -> nat) visible candidate renamed synced : permit * bool :=
 let allowed := if same_permit visible candidate then true else
   (serial_of visible <=? serial_of candidate) && fresh visible candidate in
 if allowed && renamed then (candidate,synced) else (visible,false).
Theorem visible_floor_after_sync_failure serial_of old p stale renamed synced :
 (serial_of old <= serial_of p) -> fresh old p=true -> serial_of stale < serial_of p ->
 let '(visible,ok) := save_attempt serial_of old p true false in
 ok=false /\ visible=p /\ save_attempt serial_of visible stale renamed synced=(p,false) /\
 save_attempt serial_of visible p true synced=(p,synced).
Proof. intros A F L. unfold save_attempt.
 assert (A': (serial_of old <=? serial_of p)=true) by now apply Nat.leb_le.
 assert (L': (serial_of p <=? serial_of stale)=false) by now apply Nat.leb_gt.
 assert (forward: (if same_permit old p then true else
   (serial_of old <=? serial_of p) && fresh old p)=true).
 { destruct (same_permit old p); [reflexivity|now rewrite A', F]. }
 rewrite forward; simpl. destruct (same_permit p stale) as [E|]; [subst stale; lia|].
 rewrite L'; destruct (same_permit p p); simpl; intuition. Qed.

(* The first submission of one newly selected, drained permit. Results are
   the completed checkpoint calls for that permit, not sightings of its file:
   a failed directory sync is a failure even if the rename is already visible.
   Cancellation/pacing contributes no result. Later network retries are outside
   this prefix and can submit the same checkpointed permit again. *)
Fixpoint first_submission (p:permit) (saves:list bool) : option permit :=
 match saves with nil => None | true::_ => Some p | false::rest => first_submission p rest end.
Lemma first_submission_exact p saves q : first_submission p saves = Some q <-> In true saves /\ q=p.
Proof. induction saves as [|[|] rest IH]; simpl; intuition congruence. Qed.
Definition reply_after_save cap hist p saves k i := match first_submission p saves with
 | Some q => step cap hist (Holding q) (Ack k i) | None => Holding p end.
Theorem report_requires_saved_permit_and_release cap hist p saves k i q j :
 reply_after_save cap hist p saves k i=Reported q j ->
 In true saves /\ q=p /\ k=key p /\ j=i /\ round p<i /\ In (Returned k i) hist.
Proof. unfold reply_after_save. destruct (first_submission p saves) as [sent|] eqn:E; [|discriminate].
 apply first_submission_exact in E as [S ->]. intro R. split; [exact S|].
 exact (worker_ack_exact _ _ _ _ _ _ _ R). Qed.

(* This flag describes the token held by one worker, not the current serial
   in the holder's registration slot. Reporting consumes that token. *)
Definition owns_watch s := match s with Reported _ _=>false | _=>true end.
Theorem release_watch_needs_exact_ack cap hist s e : owns_watch s=true ->
 owns_watch (step cap hist s e)=false -> exists p i, s=Holding p /\ e=Ack (key p) i /\
 round p<i /\ In (Returned (key p) i) hist /\ step cap hist s e=Reported p i.
Proof. intros O N. destruct (step cap hist s e) as [|held|q i] eqn:E; try discriminate N.
 destruct s as [|p|x n]; try discriminate O.
 - destruct e; discriminate E.
 - destruct e as [|other|k j]; [discriminate E| |].
   + cbn [step] in E. destruct (fresh p other) in E; discriminate.
   + pose proof (worker_ack_exact _ _ _ _ _ _ _ E) as [Q [K [I [L H]]]].
     subst q k i. exists p,j; auto. Qed.
Theorem completed_worker_keeps_no_watch cap hist p i es :
 owns_watch (fold_left (step cap hist) es (Reported p i))=false.
Proof. now rewrite worker_receipt_final. Qed.

(* For one holder incarnation, the installed grant and its mode/view are
   checked before registration. A serial is never reissued. A later offer
   can be installed after commit but before the old worker receives the ACK. *)
Definition may_watch (installed requested:nat) (owner:option nat) :=
 (installed =? requested) && match owner with None=>true | Some g=>negb (g =? requested) end.
Definition drop_watch (owner:option nat) (token:nat) := match owner with
 | Some g=>if g =? token then None else owner | None=>None end.
Theorem old_watch_drops_preserve_successor current tokens :
 Forall (fun old => old < current) tokens ->
 fold_left drop_watch tokens (Some current)=Some current.
Proof. induction 1 as [|old tail L _ IH]; simpl; auto.
 assert ((current =? old)=false) as D by (apply Nat.eqb_neq; lia).
 now rewrite D. Qed.
Theorem unacknowledged_watch_cannot_exclude_successor old current : old < current ->
 may_watch current current (Some old)=true /\ may_watch current old (Some old)=false /\
 may_watch current current (Some current)=false.
Proof. intros L. unfold may_watch. assert ((old =? current)=false) as O by (apply Nat.eqb_neq; lia).
 assert ((current =? old)=false) as C by (apply Nat.eqb_neq; lia).
 now rewrite !Nat.eqb_refl,O,C. Qed.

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

(* With no installation between the last drain and death, the new permit
   disappears with RAM. The slot may contain a different, older permit or
   nothing at all. No recovery event can turn that drain into a saved return. *)
Theorem unsaved_drain_dies_with_reader es p suffix :
 fold_left local_step suffix (local_step (local_step (local_run es) (Drained p)) Died)
 = Local false None (disk (local_run es)).
Proof. destruct (local_run es) as [[|] r d]; simpl;
 induction suffix as [|e suffix IH]; simpl; auto; destruct e; exact IH. Qed.

(* Scope-only recovery reads an authenticated record, not the latest grant.
   For one enrolled scope let serial_of decode its grant. A historical reply
   changes no rows; without it, allow even a committed release of the saved
   serial (a stronger adversary than refusal). Neither affects another grant. *)
Definition replay_effect cap hist p who (serial_of:permit -> nat) (committed:bool) :=
 match lookup (key p) (cache cap hist) with
 | Some (_,i) => (Some i,WriterWait.NoEffect)
 | None => (None,if committed then WriterWait.DropRow who (serial_of p) else WriterWait.NoEffect)
 end.
Theorem old_checkpoint_keeps_writer_waiting cap hist p who serial_of committed b current writer :
 serial_of p <> current -> WriterWait.holds b who current ->
 let '(ack,e) := replay_effect cap hist p who serial_of committed in
 let after := WriterWait.waiting_step writer b e in
 WriterWait.holds after who current /\ WriterWait.activate after writer = after /\
 (forall i, ack=Some i -> In (Returned (key p) i) hist).
Proof. intros N H. unfold replay_effect.
 destruct (lookup (key p) (cache cap hist)) as [[k i]|] eqn:E.
 - split; [exact H|]. split; [now apply (WriterWait.holding_blocks _ who current)|].
   intros j [= <-]. exact (proj2 (ack_requires_exact_release _ _ _ _ E)).
 - destruct committed; simpl.
   + assert (A:WriterWait.holds (WriterWait.waiting_step writer b
            (WriterWait.DropRow who (serial_of p))) who current).
     { apply WriterWait.hold_wait_step; [exact H|]. simpl. intuition. }
     split; [exact A|]. split; [exact (WriterWait.holding_blocks _ _ _ _ A)|discriminate].
   + split; [exact H|]. split; [now apply (WriterWait.holding_blocks _ who current)|discriminate].
Qed.

(* The marker and MAC checks represent the trusted directory's on-disk
   evidence. The operator's scope and serial are selectors, never evidence. *)
Definition operator_replay (marker authenticated exact_scope:bool)
    (serial_of:permit -> nat) requested (slot:option permit) :=
  if marker && authenticated && exact_scope then
    match slot with
    | Some p => if serial_of p =? requested then Some p else None
    | None => None
    end
  else None.

Theorem operator_replays_only_exact_drained_checkpoint es mark auth scope serial requested p :
  operator_replay mark auth scope serial requested (disk (local_step (local_run es) Died)) = Some p ->
  mark=true /\ auth=true /\ scope=true /\ serial p=requested /\ In (Drained p) es.
Proof.
  intros E. unfold operator_replay in E.
  destruct mark, auth, scope; simpl in E; try discriminate.
  destruct (disk (local_run es)) as [saved|] eqn:D; try discriminate.
  destruct (serial saved =? requested) eqn:S; inversion E; subst p.
  repeat split.
  - now apply Nat.eqb_eq in S.
  - now apply recovered_return_requires_drain.
Qed.

(* Stdout is a delivery step after quorum confirmation, not a second
   mutation. If delivery fails, the same saved permit still addresses the
   exact historical return and does not change any grant row. *)
Definition deliver_return (receipt : nat) (stdout_ok : bool) :=
  if stdout_ok then (true, receipt) else (false, receipt).

Theorem failed_output_can_replay_exact_return cap hist p who serial_of i :
  (exists earlier, lookup (key p) (cache cap hist) = Some (earlier, i)) ->
  deliver_return i false = (false, i) /\
  replay_effect cap hist p who serial_of true = (Some i, WriterWait.NoEffect) /\
  In (Returned (key p) i) hist.
Proof.
  intros [earlier E]. unfold replay_effect. rewrite E. repeat split.
  exact (proj2 (ack_requires_exact_release _ _ _ _ E)).
Qed.

Print Assumptions failed_output_can_replay_exact_return.
