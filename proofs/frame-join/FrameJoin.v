(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Local JoinPersist safety projection. No RTL, layout, hash function or I/O
   syscall is part of this relation. A trace is newest first. Invisible ticks,
   discarded foreign inputs and backpressure can stutter. A fence observation
   attests the specified immutable frame at the specified durable destination;
   a PCIE completion or an unconfirmed storage return is not that event. *)
From Coq Require Import Lists.List.
Import ListNotations.

Inductive session := Session (s:nat).
Inductive operation := Operation (o:nat).
Inductive ticket := Ticket (t:nat).
Inductive handle := Handle (h:nat).
Inductive pool := Pool (p:nat).
Inductive member := Member (m:nat).
Inductive generation := Generation (g:nat).
Record tag := Name { epoch:session; number:operation }.
Record destination := Place { pool_id:pool; member_id:member; extent:nat;
  placement_gen:generation; allocation_gen:generation }.
Section Join.
Context {frame reference:Type}.
(* frame is a value, not a mutable address. A realization must specify the
   canonical representation/digest predicate and justify its observations. *)
Variable valid : reference -> frame -> Prop.
Record command := Join { name:tag; write_ticket:ticket; binding:handle;
  dest:destination; expected:reference; image:frame }.
Inductive outcome := StableLocal | IntegrityFailure | Aborted.
Inductive event := Admit (c:command) | Check (c:command) (seen:frame)
  | Reject (c:command) | IssueWrite (c:command) | MediumFence (c:command) | Receipt (c:command)
  | Abort (c:command) | Reset | Return (c:command) (o:outcome).
Inductive slot := Idle | Pending (c:command) (checked received:bool)
  | Held (c:command) (o:outcome).
Definition fresh (c:command) (h:list event) :=
  forall old, In (Admit old) h -> name old <> name c.
Definition fenced c (h:list event) := exists newer older,
  h = newer ++ MediumFence c :: older /\ In (IssueWrite c) older.
Lemma fenced_more c h x : fenced c h -> fenced c (x::h).
Proof. intros [n [o [E W]]]. exists (x::n), o. split; [now rewrite E|exact W]. Qed.
Definition waiting c checked received :=
  if (checked && received)%bool then Held c StableLocal else Pending c checked received.

(* Independent nondeterministic specification. In particular MediumFence need
   not coincide with a return or even admission. Delivery can be delayed/lost.
   No successful delivery without a trustworthy fence for the full binding. *)
Inductive step (h:list event) : slot -> event -> slot -> Prop :=
| SAdmit c : fresh c h -> step h Idle (Admit c) (Pending c false false)
| SCheck c r : valid (expected c) (image c) ->
    step h (Pending c false r) (Check c (image c)) (waiting c true r)
| SReject c r : step h (Pending c false r) (Reject c) (Held c IntegrityFailure)
| SWrite s c : step h s (IssueWrite c) s
| SFence s c : In (IssueWrite c) h -> step h s (MediumFence c) s
| SReceipt c v : fenced c h ->
    step h (Pending c v false) (Receipt c) (waiting c v true)
| SAbort c v r : step h (Pending c v r) (Abort c) (Held c Aborted)
| SReset s : step h s Reset Idle
| SReturn c o : step h (Held c o) (Return c o) Idle.
Inductive run : list event -> slot -> Prop :=
| Initial : run [] Idle
| Next h s e s' : run h s -> step h s e s' -> run (e::h) s'.

(* Evidence is scoped to the current admission. A historical check/receipt
   cannot cross even a single reset. The fence itself may have completed early. *)
Definition clear x := x <> Reset /\ (forall d, x <> Admit d).
Inductive live (c:command) : list event -> Prop :=
| Opened h : live c (Admit c :: h)
| LiveMore h e : clear e -> live c h -> live c (e::h).
Inductive witnessed (c:command) (e:event) : list event -> Prop :=
| Witness h : live c h -> witnessed c e (e::h)
| Retain h x : clear x -> witnessed c e h -> witnessed c e (x::h).
Definition hash_fact c h := valid (expected c) (image c) /\ witnessed c (Check c (image c)) h.
Definition media_fact c h := fenced c h /\ witnessed c (Receipt c) h.
Definition invariant h s := match s with
  | Idle => True
  | Pending c v r => live c h /\ (v = true -> hash_fact c h) /\ (r = true -> media_fact c h)
  | Held c StableLocal => live c h /\ hash_fact c h /\ media_fact c h
  | Held c _ => live c h end.
Lemma hash_more c h x : clear x -> hash_fact c h -> hash_fact c (x::h).
Proof. intros E [V W]. split; auto. now apply Retain. Qed.
Lemma media_more c h x : clear x -> media_fact c h -> media_fact c (x::h).
Proof. intros E [F W]. split; [now apply fenced_more|now apply Retain]. Qed.
Ltac clean := split; discriminate.
Lemma invariant_stutter h s x : clear x -> invariant h s -> invariant (x::h) s.
Proof.
  intros E I. destruct s as [|c v r|c o]; simpl in *; auto.
  - destruct I as [L [V R]]. split; [now apply LiveMore|].
    split; intro H; [apply hash_more|apply media_more]; auto.
  - destruct o; simpl in *; try (now apply LiveMore).
    destruct I as [L [V R]]. split; [now apply LiveMore|].
    split; [now apply hash_more|now apply media_more].
Qed.
Lemma invariant_step h s e s' : invariant h s -> step h s e s' -> invariant (e::h) s'.
Proof.
  intros I T. destruct T; simpl in *.
  - split; [constructor|split; discriminate].
  - destruct I as [L [_ M]]. destruct r; simpl in *.
    + split; [apply LiveMore; [clean|assumption]|]. split.
      * split; [assumption|now constructor].
      * apply media_more; [clean|auto].
    + split; [apply LiveMore; [clean|assumption]|]. split; [intros _; split; [assumption|now constructor]|discriminate].
  - apply LiveMore; [clean|tauto].
  - apply invariant_stutter; [clean|assumption].
  - apply invariant_stutter; [clean|assumption].
  - destruct I as [L [V _]]. destruct v; simpl in *.
    + split; [apply LiveMore; [clean|assumption]|]. split.
      * apply hash_more; [clean|auto].
      * split; [now apply fenced_more|now constructor].
    + split; [apply LiveMore; [clean|assumption]|]. split; [discriminate|].
      intros _. split; [now apply fenced_more|now constructor].
  - apply LiveMore; [clean|tauto].
  - constructor.
  - constructor.
Qed.
Theorem reachable_invariant h s : run h s -> invariant h s.
Proof. induction 1; [constructor|eapply invariant_step; eassumption]. Qed.
Theorem stable_return_requires_both h c s : run (Return c StableLocal :: h) s ->
  hash_fact c h /\ media_fact c h.
Proof. intros R. inversion R; subst. match goal with T:step _ _ _ _ |- _ => inversion T; subst end.
  match goal with U:run _ _ |- _ => pose proof (reachable_invariant _ _ U) as H end. simpl in H; tauto. Qed.
(* Non-vacuity: both completion orders are legal for the same valid frame.
   Neither proof obtains a medium witness from the validity hypothesis. *)
Lemma both_orders c : valid (expected c) (image c) ->
  let first := [MediumFence c; IssueWrite c; Admit c] in
  run (Return c StableLocal :: Receipt c :: Check c (image c) :: first) Idle /\
  run (Return c StableLocal :: Check c (image c) :: Receipt c :: first) Idle.
Proof.
  intros V first. assert (B : run first (Pending c false false)).
  { unfold first. eapply Next; [eapply Next; [eapply Next; [apply Initial|apply SAdmit; intros old []]|apply SWrite]|apply SFence; now left]. }
  assert (F : fenced c first) by (exists [], [IssueWrite c; Admit c]; split; [reflexivity|now left]).
  assert (CheckFirst : run (Check c (image c)::first) (waiting c true false))
    by (eapply Next; [exact B|now apply SCheck]).
  assert (ReceiptFirst : run (Receipt c::first) (waiting c false true))
    by (eapply Next; [exact B|now apply SReceipt]).
  split.
  - eapply Next; [|apply SReturn]. eapply Next; [exact CheckFirst|].
    apply (SReceipt _ c true). now apply fenced_more.
  - eapply Next; [|apply SReturn]. eapply Next; [exact ReceiptFirst|now apply (SCheck _ c true)].
Qed.
End Join.
