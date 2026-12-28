(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import HostExecutorCompletion.

(* One connected, prepaid descriptor pair. Its two endpoints are never
   re-attached to a new owner. Atomic send transfers the import description
   with the job. A terminal status requires release by the kernel/provider,
   not just delivery or cancellation. The separate lock protects takeover. *)
Inductive port := Idle (next : nat) | Busy (seq : nat) | Lost.
Definition offer p transferred :=
  match p with Idle n => if transferred : bool then Busy n else p | _ => p end.
Definition reap p seq released :=
  match p with
  | Busy n => if released && (n =? seq) then Idle (S n) else Lost
  | _ => p
  end.
Definition usable p := match p with Idle _ => true | _ => false end.
Theorem denied_before_post n : offer (Idle n) false = Idle n.
Proof. reflexivity. Qed.
Theorem failed_collection_never_reuses n seq released :
  released = false \/ n <> seq ->
  forall transfer, offer (reap (Busy n) seq released) transfer = Lost.
Proof.
  intros [->|Ne] transfer; [reflexivity|]. apply Nat.eqb_neq in Ne.
  unfold reap. rewrite Ne, andb_false_r. reflexivity.
Qed.
Theorem reuse_requires_exact_release n seq released :
  usable (reap (Busy n) seq released) = true ->
  seq = n /\ released = true /\ reap (Busy n) seq released = Idle (S n).
Proof.
  unfold reap. destruct (released && (n =? seq)) eqn:E; [|discriminate].
  apply andb_true_iff in E as [-> Same]. apply Nat.eqb_eq in Same. subst. auto.
Qed.
Definition takeover (owner_running : bool) queued providers :=
  negb owner_running && ((queued + providers) =? 0).
Theorem dequeue_does_not_release alive q p :
  takeover alive (S q) p = false /\ takeover alive q (S p) = false.
Proof. unfold takeover. rewrite Nat.add_succ_r. simpl. rewrite andb_false_r. auto. Qed.
Print Assumptions reuse_requires_exact_release.
Print Assumptions dequeue_does_not_release.

(* Account terminal member and cached reads separately. Only the exact
   collection transitions the sequence number, including member errors. *)
Definition account (observed : nat * nat) (window : bool) :=
  let '(m,w) := observed in if window then (m,S w) else (S m,w).
Theorem counted_once m w hit :
  let c := account (m,w) hit in fst c + snd c = S (m+w).
Proof. destruct hit; cbn; lia. Qed.
Print Assumptions counted_once.

(* Close serializes with the send critical section. Socket shutdown wakes
   waiters but is NOT positive terminal or evidence of provider release. *)
Module Revocation.
Record view := View { live : bool; owner_claim : bool; lent : nat }.
Definition issue (v : view) : view :=
  if live v && owner_claim v then View true true (S (lent v)) else v.
Definition revoke (v : view) : view := View false (owner_claim v) (lent v).
Definition clean_retire (v : view) (busy : bool) : view :=
  if live v && negb busy && (lent v =? 0) then View false false 0 else revoke v.
Lemma revoke_does_not_return_custody v :
  owner_claim (revoke v) = owner_claim v /\ lent (revoke v) = lent v.
Proof. split; reflexivity. Qed.
Lemma close_excludes_later_issue v : issue (revoke v) = revoke v.
Proof. reflexivity. Qed.
Lemma busy_retire_does_not_unlock v : owner_claim (clean_retire v true) = owner_claim v.
Proof. unfold clean_retire, revoke. destruct (live v); reflexivity. Qed.

(* Headless or already joined carriers may no longer be polling liveness.
   A negative endpoint observation revokes, even if the cached bit was live. *)
Definition observed_retire v busy (endpoints_open : bool) :=
  if endpoints_open then clean_retire v busy else revoke v.

Lemma unobserved_disconnect_keeps_claim v busy :
  owner_claim (observed_retire v busy false) = owner_claim v.
Proof. reflexivity. Qed.

Lemma unobserved_disconnect_does_not_reap v busy :
  lent (observed_retire v busy false) = lent v.
Proof. reflexivity. Qed.

(* Interruption before the atomic syscall result is not delivery, EOF,
   a malformed packet, or a terminal failure. A retry owns the same port. *)
Definition syscall_interrupted (p : view) := p.
Lemma interrupted_issue_preserves_custody v : syscall_interrupted v = v.
Proof. reflexivity. Qed.
End Revocation.

(* Registration has a single publisher per service. Workers can only
   decrease occupied rows during its all-lanes capacity preflight. *)
Lemma registered_rows_fit cap observed current offered :
  current <= observed -> observed + offered <= cap -> current + offered <= cap.
Proof. lia. Qed.

Definition second_data_range_allowed (member_read : bool) (second_len : nat) :=
  member_read || (second_len =? 0).
Lemma cache_window_cannot_expand next :
  second_data_range_allowed false next = true -> next = 0.
Proof. cbn. apply Nat.eqb_eq. Qed.

(* The provider may point at a nonzero byte in the original sealed image.
   No negative assertion authorizes a hole without independent evidence. *)
Module SparseInput.
From Stdlib Require Import List.
Definition accept (xs : list nat) (answer : option nat) :=
  match answer with
  | None => forallb (Nat.eqb 0) xs
  | Some n => negb (nth n xs 0 =? 0)
  end.
Theorem hole_is_empty xs :
  accept xs None = true -> forall x, In x xs -> x = 0.
Proof.
  unfold accept. rewrite forallb_forall. intros H x I.
  specialize (H x I). now apply Nat.eqb_eq in H.
Qed.
Theorem positive_in_bounds xs n :
  accept xs (Some n) = true -> n < length xs /\ nth n xs 0 <> 0.
Proof.
  unfold accept. rewrite negb_true_iff, Nat.eqb_neq. intro H.
  split; [|exact H]. destruct (lt_dec n (length xs)); auto.
  exfalso. apply H. apply nth_overflow. lia.
Qed.
Print Assumptions hole_is_empty.
Print Assumptions positive_in_bounds.
End SparseInput.

(* Registration cannot stand in for an I/O claim. The child has none of
   the parent's non-stdio descriptions across exec, even on a losing start. *)
Definition inherited (fd : nat) (cloexec : bool) := (fd <? 3) || negb cloexec.
Theorem isolated_exec fd : 3 <= fd -> inherited fd true = false.
Proof. unfold inherited. rewrite orb_false_r. apply Nat.ltb_ge. Qed.
Print Assumptions isolated_exec.

(* Charge the issuing registration, not its number of connected ports.
   Awaiting a member syscall is charged one start immediately. Its byte
   surcharge is assessed before the port returns to the ready set. *)
Module LaneService.
Definition admission floor spent := Nat.max floor spent.
Definition after_issue floor spent := S (admission floor spent).
Definition bill start extra := start + extra.
Theorem no_idle_bonus clock spent : clock < after_issue clock spent.
Proof. unfold after_issue, admission. lia. Qed.
Theorem port_count_not_weight floor spent other bytes :
  admission floor spent = admission floor other ->
  bill (after_issue floor spent) bytes = bill (after_issue floor other) bytes.
Proof. unfold bill, after_issue. congruence. Qed.
Theorem waiting_wins floor a b extra : admission floor a <= admission floor b ->
  admission (admission floor a) a < bill (after_issue floor b) extra.
Proof. unfold admission, bill, after_issue. unfold admission. lia. Qed.
Print Assumptions no_idle_bonus.
Print Assumptions port_count_not_weight.
Print Assumptions waiting_wins.
End LaneService.

Module FileAssembly.
From Stdlib Require Import Arith Bool Lia.
(* One funded close group per input-independent write slot, plus the single
   protected prefix. Holds across predecessor reads and blocked rejoin are
   charged to WRITE, not to the return budget for unrelated user reads. *)
Definition grant (width held : nat) := held <? S width.
Theorem no_mount_multiplier width held : grant width held = true -> S held <= S width.
Proof. unfold grant. rewrite Nat.ltb_lt. lia. Qed.
Theorem blocked_prefix_has_follower width : 0 < width -> grant width 1 = true.
Proof. unfold grant. rewrite Nat.ltb_lt. lia. Qed.
Print Assumptions no_mount_multiplier.
Print Assumptions blocked_prefix_has_follower.
End FileAssembly.

(* Pool offers and execution are distinct resources. In particular the
   first ports of two imports cannot both be a lane's base worker. A node
   permit must survive loss of the peer, through terminal provider work. *)
Module LaneExecution.
Inductive debit := Base | Extra.
Definition choose (busy : bool) used limit :=
  if busy then if used <? limit then Some Extra else None else Some Base.
Definition charged d used := match d with Base => used | Extra => S used end.
Theorem concurrent_funded busy used limit d : used <= limit ->
  choose busy used limit = Some d -> charged d used <= limit /\
  (busy = true -> d = Extra).
Proof.
  unfold choose. destruct busy.
  - destruct (used <? limit) eqn:E; try discriminate. apply Nat.ltb_lt in E.
    intros _ H. inversion H. cbn. split; [lia | auto].
  - intros H I. inversion I. cbn. split; [exact H | discriminate].
Qed.
Theorem no_extra_base used limit : limit <= used -> choose true used limit = None.
Proof. intros H. apply Nat.ltb_ge in H. unfold choose. now rewrite H. Qed.
Theorem head_progress used limit : choose false used limit = Some Base.
Proof. reflexivity. Qed.
Print Assumptions concurrent_funded.
Print Assumptions no_extra_base.
Print Assumptions head_progress.
End LaneExecution.

(* Registration precedes every lease. A partial set of lanes cannot
   be used to discover a missing full sync_all after selection. *)
Module RegistrationMode.
Inductive mode := DataOnly | FullHandoff.
Definition issue provider complete :=
  match provider with DataOnly => false | FullHandoff => complete end.
Theorem full_before_lease p c : issue p c = true -> p = FullHandoff /\ c = true.
Proof. destruct p; simpl; intuition congruence. Qed.
Print Assumptions full_before_lease.
End RegistrationMode.

Module PortContract.
(* A packet's operation is not decoded until an import lends rights.
   Check agreement before installing *any* slot of a registration. *)
Definition accepts (provider client : list nat) : bool :=
  if list_eq_dec Nat.eq_dec provider client then true else false.
Theorem complete_only p c : accepts p c = true -> p = c.
Proof. unfold accepts. destruct (list_eq_dec Nat.eq_dec p c); congruence. Qed.
Theorem no_partial p c i op : accepts p c = true -> nth_error c i = Some op -> nth_error p i = Some op.
Proof. intros H. apply complete_only in H. now subst. Qed.
Print Assumptions complete_only.
Print Assumptions no_partial.
End PortContract.

(* An optional cache cannot be a progress prerequisite. Transient bytes
   come from the import, not from its current number of attachments. *)
Module ReadWorkingSet.
Inductive funding := Resident | Transient | Refused.
Definition admit (cache : bool) (used size bound : nat) :=
  if cache then Resident else if used + size <=? bound then Transient else Refused.
Definition register f := match f with Resident => true | _ => false end.
Theorem no_cache_can_progress used size bound :
  used + size <= bound -> admit false used size bound = Transient.
Proof. intro H. unfold admit. now rewrite (proj2 (Nat.leb_le _ _) H). Qed.
Theorem transient_is_bounded cache used size bound :
  admit cache used size bound = Transient ->
  used + size <= bound /\ register Transient = false /\ (used + size) - size = used.
Proof.
  unfold admit. destruct cache; [discriminate|].
  destruct (used + size <=? bound) eqn:E; [|discriminate].
  apply Nat.leb_le in E. intro. simpl. repeat split; lia.
Qed.
Theorem saturated_attachments used first second bound :
  bound < used + first + second -> admit false (used + first) second bound = Refused.
Proof. intro H. unfold admit. now rewrite (proj2 (Nat.leb_gt _ _) H). Qed.
End ReadWorkingSet.

(* A file seal may need original bytes even for a fully covered chunk.
   At width one it must not queue behind a stopped application read. The
   verified base and its install successively spend the same capacity,
   never reserving installation while waiting to acquire a source. *)
Module WritePredecessor.
Inductive phase := NeedFrame | Checking | Ready | Installing | Done | Refused.
Record state := S { reader_busy : bool; writer : phase; physical : nat }.
Inductive step : state -> state -> Prop :=
| post r n : step (S r NeedFrame n) (S r Checking n)
| verify r n : step (S r Checking n) (S r Ready n)
| reject r n : step (S r Checking n) (S r Refused n)
| issue r n : step (S r Ready n) (S r Installing n)
| collect r n : step (S r Installing n) (S r Done (Datatypes.S n)).
Theorem width_one n : step (S true NeedFrame n) (S true Checking n) /\
  step (S true Checking n) (S true Ready n) /\
  step (S true Ready n) (S true Installing n) /\
  step (S true Installing n) (S true Done (Datatypes.S n)).
Proof. repeat split; constructor. Qed.
Theorem no_false_installs a b : step a b -> physical a <> physical b -> writer a = Installing.
Proof. intros H D. destruct H; simpl in *; congruence. Qed.
Theorem no_skip r n a : step a (S r Installing n) -> a = S r Ready n.
Proof. intro H. inversion H; reflexivity. Qed.
End WritePredecessor.

(* Polling for a fresh workspace is not an export request. On provider
   loss retain the fenced import and serve observations until shutdown. *)
Module LostControl.
Inductive activity := Monitor | Maintain | Shutdown.
Definition choose (shutdown lost : bool) :=
  if shutdown then Shutdown else if lost then Monitor else Maintain.
Theorem no_loss_release : choose false true = Monitor.
Proof. reflexivity. Qed.
Theorem no_fenced_maintenance stop : choose stop true <> Maintain.
Proof. destruct stop; discriminate. Qed.
Theorem shutdown_still_works lost : choose true lost = Shutdown.
Proof. reflexivity. Qed.
End LostControl.

(* A live provider, port and epoch are insufficient: the lent member and
   the duty must be attached to exactly the same imported Pool. Identity
   is an allocation instance retained by a Weak, not a reusable label. *)
Module MemberImport.
Definition register (owner : option nat) candidate :=
  match owner with None => Some candidate | Some _ => owner end.
Definition lend (owner : option nat) (duty : nat) (live : bool) :=
  match owner with Some id => live && Nat.eqb id duty | None => false end.
Theorem no_rebind id another : register (Some id) another = Some id.
Proof. reflexivity. Qed.
Theorem no_foreign_loan owner duty live :
  lend owner duty live = true -> owner = Some duty /\ live = true.
Proof.
  destruct owner as [id|]; simpl; [|discriminate].
  rewrite andb_true_iff, Nat.eqb_eq. intros [L E]. now subst.
Qed.
Print Assumptions no_rebind.
Print Assumptions no_foreign_loan.
End MemberImport.
