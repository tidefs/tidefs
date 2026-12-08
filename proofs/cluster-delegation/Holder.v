(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.

(* One authenticated (pool, dataset, holder, incarnation). Counters never wrap.
   Work IDs name individual uses, not RPCs: a use ends only after its last
   side effect, including kernel/DMA access, is known to have drained. *)
Inductive mode := Read | Write.
Record grant := Grant { serial : nat; right : mode }.
Record slot := Slot { ticket : grant; high : nat; pins : list nat }.
Record holder := Holder { stopped : nat; resident : option slot }.
Definition initial := Holder 0 None.
Definition permits (m op : mode) :=
  match m, op with Read, Write => false | _, _ => true end.

Definition settle floor s :=
  match s with
  | Some (Slot t _ []) => if serial t <=? floor then Holder floor None
                          else Holder floor s
  | _ => Holder floor s
  end.
Definition offer h t :=
  match resident h with
  | None => if stopped h <? serial t then Holder (stopped h) (Some (Slot t 0 [])) else h
  | Some _ => h
  end.
Definition recall h g := settle (Nat.max g (stopped h)) (resident h).
Definition begin_use h g op id :=
  match resident h with
  | Some s => if (g =? serial (ticket s)) && (stopped h <? g) &&
                 permits (right (ticket s)) op && (high s <? id)
              then Some (Holder (stopped h) (Some (Slot (ticket s) id (id :: pins s))))
              else None
  | None => None end.
Definition end_use h g id :=
  match resident h with
  | Some s => if g =? serial (ticket s)
              then settle (stopped h) (Some (Slot (ticket s) (high s) (remove Nat.eq_dec id (pins s))))
              else h
  | None => h end.
Definition can_return h g := (0 <? g) && (g <=? stopped h) &&
  match resident h with None => true | Some s => g <? serial (ticket s) end.

Inductive event := Offer (t:grant) | Recall (g:nat) | Begin (g:nat) (op:mode) (id:nat) | EndUse (g id:nat).
Definition step h e := match e with
  | Offer t => offer h t | Recall g => recall h g | EndUse g id => end_use h g id
  | Begin g op id => match begin_use h g op id with Some next => next | None => h end end.
Definition run := fold_left step.

Definition above g o := match o with Some s => g < serial (ticket s) | None => True end.
Lemma settled_floor f o : stopped (settle f o) = f.
Proof. destruct o as [[t hi [|i rest]]|]; simpl; auto. now destruct (serial t <=? f). Qed.
Lemma settled_above f o g : above g o -> above g (resident (settle f o)).
Proof. destruct o as [[t hi [|i rest]]|]; simpl; auto. destruct (serial t <=? f); simpl; auto. Qed.
Lemma return_exact h g : can_return h g = true <-> 0 < g /\ g <= stopped h /\ above g (resident h).
Proof. unfold can_return. rewrite !andb_true_iff, Nat.ltb_lt, Nat.leb_le.
 destruct (resident h); simpl; [rewrite Nat.ltb_lt|]; tauto. Qed.
Lemma begin_exact h g op id next : begin_use h g op id = Some next ->
  exists s, resident h = Some s /\ g = serial (ticket s) /\ stopped h < g /\
    permits (right (ticket s)) op = true /\ high s < id /\
    next = Holder (stopped h) (Some (Slot (ticket s) id (id :: pins s))).
Proof. unfold begin_use. destruct (resident h) as [s|] eqn:R; try discriminate.
 destruct (_ && _) eqn:B; try discriminate. intros [= <-]. exists s.
 rewrite !andb_true_iff, Nat.eqb_eq, !Nat.ltb_lt in B. tauto. Qed.

(* A return is perpetual for this incarnation, even with arbitrary future
   deliveries. No assumption of FIFO, reliable delivery or unique delivery. *)
Lemma return_step h g e : can_return h g = true -> can_return (step h e) g = true.
Proof. rewrite !return_exact. intros (P & F & A). destruct e as [t|r|r op id|r id]; simpl.
 - unfold offer. destruct (resident h) as [s|] eqn:R; [now rewrite R|].
   destruct (stopped h <? serial t) eqn:B; [apply Nat.ltb_lt in B; simpl; lia|now rewrite R].
 - unfold recall. rewrite settled_floor. split; [assumption|]. split; [lia|now apply settled_above].
 - destruct (begin_use h r op id) as [next|] eqn:B; [|auto].
   apply begin_exact in B as (s & R & _ & _ & _ & _ & ->). rewrite R in A. simpl. auto.
 - unfold end_use. destruct (resident h) as [s|] eqn:R; [|now rewrite R]. destruct (_ =? _) eqn:E; [|now rewrite R].
   rewrite settled_floor. split; [assumption|]. split; [assumption|now apply settled_above].
Qed.
Theorem return_permanent h g events : can_return h g = true -> can_return (run events h) g = true.
Proof. revert h; induction events as [|e es IH]; simpl; auto using return_step. Qed.
Theorem no_resurrection h g events old op id : can_return h g = true -> old <= g ->
  begin_use (run events h) old op id = None.
Proof. intros R L. apply (return_permanent _ _ events), return_exact in R as (_ & F & _).
 destruct (begin_use _ _ _ _) as [next|] eqn:E; auto. apply begin_exact in E as (? & _ & _ & B & _); lia. Qed.
Theorem read_grant_cannot_write h g id next : begin_use h g Write id = Some next ->
  exists s, resident h = Some s /\ right (ticket s) = Write.
Proof. intros E. apply begin_exact in E as (s & R & _ & _ & M & _).
 exists s; split; auto. destruct (right (ticket s)); [discriminate|auto]. Qed.

Definition pinned h g id := exists s, resident h = Some s /\ serial (ticket s) = g /\ In id (pins s).
Lemma pin_settle f s g id : serial (ticket s) = g -> In id (pins s) -> pinned (settle f (Some s)) g id.
Proof. destruct s as [t hi [|i rest]]; simpl; [tauto|]. intros E I. exists (Slot t hi (i::rest)); auto. Qed.
Definition discharges e g id := match e with EndUse k i => k = g /\ i = id | _ => False end.
Lemma pin_survives h g id e : pinned h g id -> ~ discharges e g id -> pinned (step h e) g id.
Proof. intros (s & R & G & I) N. destruct e as [t|r|r op i|r i]; simpl.
 - unfold offer; rewrite R. exists s; auto.
 - unfold recall; rewrite R. now apply pin_settle.
 - destruct (begin_use h r op i) as [next|] eqn:B; [|exists s; auto].
   apply begin_exact in B as (u & U & _ & _ & _ & _ & ->). rewrite R in U; injection U as <-.
   eexists; split; [reflexivity|]. simpl; auto.
 - unfold end_use; rewrite R. destruct (r =? serial (ticket s)) eqn:B; [|exists s; auto].
   apply Nat.eqb_eq in B. apply pin_settle; [exact G|]. simpl. apply in_in_remove; [intro EQ; apply N; split; congruence|assumption].
Qed.
Theorem cannot_return_undrained h g id es : pinned h g id -> Forall (fun e => ~ discharges e g id) es ->
  can_return (run es h) g = false.
Proof. intros P L. assert (pinned (run es h) g id) as (s & R & G & I).
 { revert h P; induction L; simpl; auto using pin_survives. }
 destruct (can_return _ _) eqn:B; auto. apply return_exact in B as (_ & _ & A).
 rewrite R in A. unfold above in A. lia. Qed.

(* Ending the device use and recalling the grant do not release its cache pin. *)
Theorem reader_cache_blocks_return_after_device_drain h serial cache device :
  pinned h serial cache -> device <> cache ->
  can_return (recall (end_use h serial device) serial) serial = false.
Proof.
  intros P D.
  change (can_return (run [EndUse serial device; Recall serial] h) serial = false).
  eapply cannot_return_undrained; [exact P|].
  constructor; [cbn; intuition|].
  constructor; [cbn; tauto|constructor].
Qed.
