(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One stamp per dataset incarnation and immutable version. The pin identifies
   allocations, not just a revision number which rollback might reuse. *)
Record Stamp := Bound { dataset : nat; inode : nat; predecessor : nat;
                       version : nat; pins : nat; codec : nat }.
Definition equal (a b : Stamp) : {a=b} + {a<>b}.
Proof. decide equality; apply Nat.eq_dec. Defined.
Inductive Report := InFlight | Failed | Verified (parent : nat).
Definition Frontier := nat -> nat -> option nat.
Definition install (captured live : Stamp) (result : Report) (base : Frontier) :=
  match result with
  | Verified parent => if equal captured live then
      fun d i => if (d =? dataset captured) && (i =? inode captured)
                 then Some parent else base d i
    else base
  | _ => base
  end.
Theorem no_stale_install captured live result base :
  captured <> live -> install captured live result base = base.
Proof. intros H. destruct result; cbn; try reflexivity. destruct (equal captured live); congruence. Qed.
Theorem unchanged_without_verified_report captured live result base :
  (forall p, result <> Verified p) -> install captured live result base = base.
Proof. intros H. destruct result; cbn; try reflexivity. exfalso. apply (H parent). reflexivity. Qed.
Theorem retains_peer_frontier captured live result base d i :
  d <> dataset captured \/ i <> inode captured ->
  install captured live result base d i = base d i.
Proof.
  intros H. destruct result; cbn; try reflexivity.
  destruct (equal captured live); try reflexivity.
  destruct H as [H|H]; apply Nat.eqb_neq in H; rewrite H; now rewrite ?andb_false_r.
Qed.
Theorem only_exact_dependency captured live result base d i r :
  base d i <> Some r -> install captured live result base d i = Some r ->
  captured = live /\ d = dataset captured /\ i = inode captured /\ result = Verified r.
Proof.
  destruct result; cbn; try congruence.
  destruct (equal captured live); try congruence.
  destruct ((d =? dataset captured) && (i =? inode captured)) eqn:E; try congruence.
  apply andb_true_iff in E. destruct E as [D I].
  apply Nat.eqb_eq in D. apply Nat.eqb_eq in I. intros _ H. inversion H. auto.
Qed.
Print Assumptions only_exact_dependency.
Print Assumptions retains_peer_frontier.

(* The stale graph nominates only this attempt's newly written objects.
   A nomination cannot itself release an address. The normal reclaim path
   must still have selected the obligation and revalidated every hold. *)
Definition omit_stale (nominated exact held selected : bool) :=
  nominated && exact && negb held && selected.
Theorem nomination_never_overrides_pin named exact selected :
  omit_stale named exact true selected = false.
Proof. destruct named, exact, selected; reflexivity. Qed.
Theorem nomination_is_not_selection named exact held :
  omit_stale named exact held false = false.
Proof. unfold omit_stale. rewrite andb_false_r. reflexivity. Qed.
Print Assumptions nomination_never_overrides_pin.
Print Assumptions nomination_is_not_selection.

(* Waiting for authority is distinguishable from a terminal member errno,
   including EBUSY and EAGAIN. Only an unobserved terminal is pollable. *)
Module ClosePoll.
Inductive event := LockBusy | NotReady | Terminated (errno : nat).
Definition repoll e := match e with Terminated _ => false | _ => true end.
Theorem no_errno_retry err : repoll (Terminated err) = false.
Proof. reflexivity. Qed.
Print Assumptions no_errno_retry.
End ClosePoll.

(* A close with existing contents must return to the same incarnation of
   its predecessor after every asynchronous read. Evidence for the parent
   and the materialized edges is independently rechecked before a write.
   A new implicit empty parent requires a guarded absence observation. *)
Module CloseBase.
From Stdlib Require Import Arith Bool List.
Inductive base := Implicit | Stored (birth : nat).
Definition current x y := match x,y with
  | Implicit,Implicit => true
  | Stored a,Stored b => a =? b
  | _,_ => false
  end.
Definition may_issue x y grant edges := current x y && grant && forallb (fun v => v) edges.
Theorem no_stale_issue x y grant edges : may_issue x y grant edges = true ->
  x = y /\ grant = true /\ Forall (fun v => v = true) edges.
Proof.
  unfold may_issue. rewrite !andb_true_iff, forallb_forall, Forall_forall.
  intros [[C G] H]. split; [|auto]. destruct x,y; simpl in C; try discriminate; auto.
  apply Nat.eqb_eq in C. now subst.
Qed.
Theorem no_implicit_on_failed_read n g es : may_issue (Stored n) Implicit g es = false.
Proof. reflexivity. Qed.
Print Assumptions no_stale_issue.
Print Assumptions no_implicit_on_failed_read.
End CloseBase.

Module EncodedSeed.
(* A partial patch needs the logical predecessor, not the physical length
   of its frame. Unsupported codecs decline. Corruption is not absence. *)
Inductive result := Bad | Unsupported | Verified.
Definition accept (matched decoded : bool) (wanted actual : nat) (supported : bool) :=
  if matched then
    if supported then if decoded && Nat.eqb wanted actual then Verified else Bad
    else Unsupported
  else Bad.
Lemma inherits matched decoded wanted actual supported :
  accept matched decoded wanted actual supported = Verified ->
  matched = true /\ decoded = true /\ wanted = actual /\ supported = true.
Proof.
  destruct matched, supported, decoded; simpl; try discriminate.
  destruct (Nat.eqb wanted actual) eqn:E; try discriminate. apply Nat.eqb_eq in E. auto.
Qed.
Lemma no_corrupt_fallback decoded wanted actual supported :
  accept false decoded wanted actual supported = Bad.
Proof. reflexivity. Qed.
Print Assumptions inherits.
Print Assumptions no_corrupt_fallback.
End EncodedSeed.

From Stdlib Require Import List Lia.
Module GraphReceipt.
Import ListNotations.
(* Located rows have explicit boundaries, not a byte stride inferred from
   an adjacent placement. A single wire slab serves all physical targets. *)
Definition interval (start finish : nat) (slab : list nat) :=
  firstn (finish - start) (skipn start slab).
Theorem wire_interval sub before after :
  interval (length before) (length (before ++ sub)) (before ++ sub ++ after) = sub.
Proof.
  unfold interval. rewrite app_length, skipn_app, skipn_all, Nat.sub_diag. cbn.
  replace (length before + length sub - length before) with (length sub) by lia.
  rewrite firstn_app, firstn_all, Nat.sub_diag, app_nil_r. reflexivity.
Qed.
Print Assumptions wire_interval.
End GraphReceipt.

Module ForcedBoundary.
(* A spent member write cannot be repeated. A hard threshold or automatic
   commit transfers the reply to a publication demand. Closing the install
   side of a grant is not the same as releasing the staged root debit. *)
Inductive stage := Seal | Bound | Due | Posted | Selected | Fenced.
Definition join (forced : bool) := if forced then Due else Bound.
Definition issue (other : nat) (ticket : bool) :=
  if (other =? 0) && ticket then Posted else Due.
Definition terminal (verified : bool) := if verified then Selected else Fenced.
Definition success s := match s with Bound | Selected => true | _ => false end.
Theorem other_installs_wait n t : issue (S n) t = Due.
Proof. reflexivity. Qed.
Theorem promised_requires_selection n t : success (issue n t) = false.
Proof. unfold issue. destruct (_ && _); reflexivity. Qed.
Theorem no_replay n t : issue n t <> Seal.
Proof. unfold issue. destruct (_ && _); discriminate. Qed.
Theorem late_ack v : success (terminal v) = true -> v = true.
Proof. destruct v; simpl; congruence. Qed.
Theorem bound_deferred : success (join true) = false /\ success (join false) = true.
Proof. split; reflexivity. Qed.
Print Assumptions other_installs_wait.
Print Assumptions promised_requires_selection.
Print Assumptions no_replay.
Print Assumptions late_ack.
Print Assumptions bound_deferred.
End ForcedBoundary.

Module ForcedDebt.
(* Pressure admission belongs to the dataset's current commit group, not
   to any individual reply or shared worker. A retry of that group must
   select the already materialized rows, not start a second upload. *)
Definition clear (due : option nat) (verified : option nat) : option nat :=
  match due, verified with
  | Some a, Some b => if Nat.eqb a b then None else due
  | _, _ => due
  end.
Theorem timeout_keeps_due g : clear (Some g) None = Some g.
Proof. reflexivity. Qed.
Theorem unrelated_selection g other : g <> other -> clear (Some g) (Some other) = Some g.
Proof. intros H. apply Nat.eqb_neq in H. cbn. now rewrite H. Qed.
Theorem release_only_at_selection g finish :
  clear (Some g) finish = None -> finish = Some g.
Proof. destruct finish as [x|]; cbn; try discriminate.
  destruct (g =? x) eqn:E; try discriminate. apply Nat.eqb_eq in E. congruence.
Qed.
Print Assumptions timeout_keeps_due.
Print Assumptions unrelated_selection.
Print Assumptions release_only_at_selection.
End ForcedDebt.

Module UnattendedGroup.
(* A cancelled request does not own the epoch. A later WRITE may drive
   publication of a verified, unpaid group *before* applying its edit.
   Cancellation of that WRITE cannot withdraw a transfer already made. *)
Inductive state := Paid | Owed (epoch : nat) | Selecting (epoch : nat) | Fenced.
Inductive action := Apply | Park | Drive (epoch : nat) | Join (epoch : nat) | Cancel.
Definition next (s : state) (cancelled busy : bool) :=
  match s with
  | Selecting n => Join n
  | Fenced => Cancel
  | _ => if cancelled then Cancel else if busy then Park else
           match s with Paid => Apply | Owed n => Drive n | _ => Cancel end
  end.
Lemma edit_only_after s c b : next s c b = Apply -> s = Paid /\ c = false /\ b = false.
Proof. destruct s,c,b; simpl; intuition congruence. Qed.
Lemma cancelled_join n b : next (Selecting n) true b = Join n.
Proof. reflexivity. Qed.
Lemma resume n : next (Owed n) false false = Drive n.
Proof. reflexivity. Qed.
Print Assumptions edit_only_after.
Print Assumptions cancelled_join.
Print Assumptions resume.
End UnattendedGroup.

Module AllocationConsumer.
(* A planned key union prices a finite logical cap or a policy observation.
   It is not the physical admission, old-content check or new receipt. *)
Definition accepts (limit : option nat) (bytes : nat) (paid old ranges : bool) :=
  paid && old && ranges && match limit with Some cap => Nat.leb bytes cap | None => true end.
Theorem unbounded x y paid old ranges :
  accepts None x paid old ranges = accepts None y paid old ranges.
Proof. reflexivity. Qed.
Theorem cap_preserved cap x paid old ranges : accepts (Some cap) x paid old ranges = true ->
  x <= cap /\ paid = true /\ old = true /\ ranges = true.
Proof. unfold accepts. repeat rewrite andb_true_iff. rewrite Nat.leb_le. tauto. Qed.
Print Assumptions unbounded.
Print Assumptions cap_preserved.
End AllocationConsumer.

Module BorrowedRows.
(* Resolve once per key in the union of the sorted base and touched
   streams. Dropped sparse rows are edits, not inherited references. *)
Inductive source := Inherit | Omit | Replace (birth : nat).
Definition row (prior : option nat) (s : source) :=
  match s with Inherit => prior | Omit => None | Replace n => Some n end.
Definition replay (prior : option nat) (s : source) :=
  let kept := match s with Inherit => prior | _ => None end in
  match s with Replace n => Some n | _ => kept end.
Theorem same_visible prior s : row prior s = replay prior s.
Proof. destruct s; reflexivity. Qed.
Theorem no_stale_inherit before after :
  row before Inherit = row after Inherit -> before = after.
Proof. exact (fun H => H). Qed.
Theorem omission_wins prior : row prior Omit = None.
Proof. reflexivity. Qed.
Print Assumptions same_visible.
Print Assumptions no_stale_inherit.
Print Assumptions omission_wins.
End BorrowedRows.

Module ColdFileAllocation.
(* A full overwrite of one selected row can omit the predecessor for
   encoding, but not for proving its existing allocation on a cache miss. *)
Definition paid (hit parent single old_bytes same_birth : bool) :=
  hit || (parent && single && old_bytes && same_birth).
Theorem cold p s b i : paid false p s b i = true ->
  p = true /\ s = true /\ b = true /\ i = true.
Proof. destruct p,s,b,i; cbn; intuition discriminate. Qed.
Theorem no_old_bytes p s i : paid false p s false i = false.
Proof. destruct p,s; reflexivity. Qed.
Print Assumptions cold.
Print Assumptions no_old_bytes.
End ColdFileAllocation.
