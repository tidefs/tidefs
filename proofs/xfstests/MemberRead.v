(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Import ListNotations.
Local Open Scope bool_scope.

(* One sequential raw device reader and a separate, mounted file. Raw
   reads report bytes consumed, not a snapshot of the device image. Each
   Publish is an acknowledged write followed by successful file fsync. *)
Inductive event := RawRead (count : nat) | RawEOF | Publish (generation : nat) | Reopen.
Record state := State {
  consumed : nat; reader_done : bool; committed : nat;
  write_during_scan : bool; reopen_after_scan : bool
}.
Definition initial := State 0 false 0 false false.

Definition step capacity s e :=
  match e with
  | RawRead n =>
      if negb (reader_done s) && (0 <? n) && (n <=? capacity - consumed s) then
        Some (State (consumed s + n) false (committed s) (write_during_scan s) false)
      else None
  | RawEOF =>
      if negb (reader_done s) && (consumed s =? capacity) then
        Some (State (consumed s) true (committed s) (write_during_scan s) false)
      else None
  | Publish g =>
      if negb (reopen_after_scan s) && (g =? S (committed s)) then
        Some (State (consumed s) (reader_done s) g
          (write_during_scan s || ((0 <? consumed s) && (consumed s <? capacity) && negb (reader_done s))) false)
      else None
  | Reopen =>
      if reader_done s && write_during_scan s && negb (reopen_after_scan s) then
        Some (State (consumed s) true (committed s) true true)
      else None
  end.

Fixpoint run capacity s events :=
  match events with
  | [] => Some s
  | e :: tail => match step capacity s e with
                  | Some t => run capacity t tail | None => None end
  end.

Theorem raw_step_noninterference capacity s e t :
  (e = RawEOF \/ exists n, e = RawRead n) -> step capacity s e = Some t ->
  committed t = committed s.
Proof.
  intros [->|[n ->]]; cbn [step];
    destruct (_ && _) eqn:E; intros H; inversion H; reflexivity.
Qed.

Theorem raw_prefix_noninterference capacity s events t :
  Forall (fun e => e = RawEOF \/ exists n, e = RawRead n) events ->
  run capacity s events = Some t -> committed t = committed s.
Proof.
  intros H. revert s t. induction H; cbn; intros s t E.
  - now inversion E.
  - destruct (step capacity s x) as [u|] eqn:S; [|discriminate].
    rewrite (IHForall u t E). exact (raw_step_noninterference capacity s x u H S).
Qed.

Definition invariant capacity s :=
  consumed s <= capacity /\ (reader_done s = true -> consumed s = capacity) /\
  (reopen_after_scan s = true -> reader_done s = true /\ write_during_scan s = true) /\
  (write_during_scan s = true -> 0 < committed s).

Lemma step_invariant capacity s e t :
  invariant capacity s -> step capacity s e = Some t -> invariant capacity t.
Proof.
  unfold invariant. intros [Bound [EOF [_ Write]]]. destruct e; cbn [step].
  - destruct (_ && _) eqn:E; intros H; inversion H; subst; simpl.
    apply andb_true_iff in E as [_ B]. apply Nat.leb_le in B. repeat split; auto; lia || discriminate.
  - destruct (_ && _) eqn:E; intros H; inversion H; subst; simpl.
    apply andb_true_iff in E as [_ B]. apply Nat.eqb_eq in B. repeat split; auto; discriminate.
  - destruct (_ && _) eqn:E; intros H; inversion H; subst; simpl.
    apply andb_true_iff in E as [_ B]. apply Nat.eqb_eq in B. repeat split; auto; lia || discriminate.
  - destruct (_ && _) eqn:E; intros H; inversion H; subst; simpl.
    apply andb_true_iff in E as [R _]. apply andb_true_iff in R as [D W].
    repeat split; auto.
Qed.

Lemma run_invariant capacity s events t :
  invariant capacity s -> run capacity s events = Some t -> invariant capacity t.
Proof.
  revert s t. induction events as [|e es IH]; cbn; intros s t I H.
  - now inversion H; subst.
  - destruct (step capacity s e) as [u|] eqn:S; [|discriminate].
    apply (IH u t); [eapply step_invariant; eauto|exact H].
Qed.

Definition expected size generation offset :=
  if offset <? size then Some ((generation * 29 + offset) mod 256) else None.
Definition verdict capacity events :=
  match run capacity initial events with
  | Some t => if reopen_after_scan t then Some (committed t) else None
  | None => None
  end.

Theorem accepted_scan_completed capacity events g :
  verdict capacity events = Some g ->
  exists t, run capacity initial events = Some t /\ consumed t = capacity /\
    write_during_scan t = true /\ 0 < g /\ committed t = g.
Proof.
  unfold verdict. destruct (run capacity initial events) as [t|] eqn:R; [|discriminate].
  destruct (reopen_after_scan t) eqn:B; intro E; [inversion E; subst|discriminate].
  assert (I : invariant capacity initial) by (unfold invariant, initial; simpl; repeat split; lia || discriminate).
  destruct (run_invariant _ _ _ _ I R) as [_ [EOF [Reopened Published]]].
  destruct (Reopened B) as [D W]. exists t. repeat split; auto.
Qed.
