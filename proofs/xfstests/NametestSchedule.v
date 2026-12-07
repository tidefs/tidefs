(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Sorting.Sorted Lia.
Require Import Links Nametest.
Import ListNotations.
Inductive op := Create | Unlink | Stat.
Definition attempt := (op * nat)%type.
Definition observed e : option attempt := match e with
 | New k _ | ExistsAlready k => Some (Create,k)
 | Removed k | MissingName UnlinkMiss k => Some (Unlink,k)
 | Found k _ | MissingName StatMiss k => Some (Stat,k)
 | Unexpected => None end.
Definition eq_op (a b : op) := match a,b with
 | Create,Create | Unlink,Unlink | Stat,Stat => true | _,_ => false end.
Definition matches_attempt (a : attempt) (e : event) := match observed e with
 | Some (o,k) => eq_op (fst a) o && Nat.eqb (snd a) k | None => false end.
Lemma matches_exact a e : matches_attempt a e = true <-> observed e = Some a.
Proof. destruct a as [o k]; destruct e; try destruct op0; destruct o;
  cbn; try (split; discriminate); rewrite ?Nat.eqb_refl;
  try (rewrite Nat.eqb_eq; split; [intros ->; reflexivity|intros [= ->]; reflexivity]). Qed.
Fixpoint ordered (plan : list attempt) events := match plan,events with
 | [],[] => true | a::p,e::es => matches_attempt a e && ordered p es
 | _,_ => false end.
Theorem ordered_exact plan events : ordered plan events = true <->
  Forall2 (fun a e => observed e = Some a) plan events.
Proof. revert events; induction plan as [|a p IH]; intros [|e es]; cbn;
  try (split; [discriminate|inversion 1]); [split; constructor|].
  rewrite andb_true_iff, matches_exact, IH; split.
  - intros [? ?]; constructor; assumption.
  - inversion 1; auto.
Qed.
Theorem checked_history plan events start final :
  (ordered plan events = true /\ replay start events = Some final) <->
  (Forall2 (fun a e => observed e = Some a) plan events /\ history start events final).
Proof. now rewrite ordered_exact, replay_exact. Qed.

(* A successful O_EXCL create can report a delayed error on close. It still
   identifies the scheduled name, but cannot certify a namespace transition. *)
Inductive report := Plain (ev:event) | CloseFailed (key errno:nat).
(* Use a small exponent so extraction does not emit a chain of 4095 successors. *)
Definition valid_errno n := (1 <=? n) && (n <=? Nat.pred (2 ^ 12)).
Definition same_report (a:attempt) r := match r with
 | Plain e => matches_attempt a e
 | CloseFailed k n => valid_errno n && eq_op (fst a) Create && Nat.eqb (snd a) k end.
Definition model_event r := match r with Plain e => e | CloseFailed _ _ => Unexpected end.
Fixpoint aligned plan rs := match plan,rs with
 | [],[] => true | a::p,r::tl => same_report a r && aligned p tl | _,_ => false end.
Inductive verdict := Incomplete | Fault | Accepted (last:dir).
Definition decide complete plan rs start := if complete && aligned plan rs then
 match replay start (map model_event rs) with None => Fault | Some d => Accepted d end else Incomplete.
Lemma close_intent a k n : same_report a (CloseFailed k n) = true <->
  1 <= n /\ n <= 4095 /\ a = (Create,k).
Proof. destruct a as [o i]; unfold same_report,valid_errno; cbn [fst snd].
 rewrite !andb_true_iff, !Nat.leb_le, Nat.eqb_eq. destruct o; cbn; intuition congruence. Qed.
Lemma aligned_plain p es : aligned p (map Plain es) = ordered p es.
Proof. revert es; induction p as [|a p IH];intros [|e es];cbn;try reflexivity. now rewrite IH. Qed.
Lemma events_plain es : map model_event (map Plain es) = es.
Proof. induction es; cbn; congruence. Qed.
Lemma success_plain rs start last : replay start (map model_event rs) = Some last -> exists es, rs=map Plain es.
Proof. revert start; induction rs as [|r rs IH]; intros start H; [exists [];reflexivity|].
 destruct r as [e|k err]; cbn [map model_event replay] in H; [|discriminate].
 destruct (advance start e) as [mid|] eqn:E; [|discriminate].
 destruct (IH mid H) as [es ->]. exists (e::es); reflexivity. Qed.
Theorem accepted_exact c p rs start last : decide c p rs start = Accepted last <->
 c = true /\ exists es, rs = map Plain es /\ ordered p es = true /\ history start es last.
Proof. unfold decide; split.
 - destruct (c && aligned p rs) eqn:H; [|discriminate].
   destruct (replay start (map model_event rs)) as [d|] eqn:R; [|discriminate].
   intros [= ->]. apply andb_true_iff in H as [C A]. split;[exact C|].
   destruct (success_plain _ _ _ R) as [es ->]; rewrite aligned_plain in A; rewrite events_plain in R.
   exists es; repeat split; auto. now apply replay_exact.
 - intros [-> [es [-> [O H]]]]. rewrite aligned_plain,O,events_plain. apply replay_exact in H. now rewrite H. Qed.
Lemma close_never_replays pre suf k err start : replay start (map model_event (pre ++ CloseFailed k err :: suf)) = None.
Proof. revert start; induction pre as [|r pre IH];intros start; cbn [app map replay model_event];[reflexivity|]. destruct (advance start (model_event r));auto. Qed.
Theorem close_exact c p pre suf k err start : decide c p (pre ++ CloseFailed k err :: suf) start =
 if c && aligned p (pre ++ CloseFailed k err :: suf) then Fault else Incomplete.
Proof. unfold decide; now rewrite close_never_replays. Qed.

(* On this initially empty, single-threaded workload a create leaves its
   target live, an unlink leaves it absent, and a stat leaves it alone.
   Project the ideal cleanup from the independent plan, even when a report
   has already contradicted the namespace model. *)
Definition mark_live (live : list nat) (a : attempt) := match a with
  | (Create,k) => k :: remove Nat.eq_dec k live
  | (Unlink,k) => remove Nat.eq_dec k live
  | (Stat,_) => live end.
Definition last_mark k (b : bool) (a : attempt) := match a with
  | (Create,i) => if Nat.eqb k i then true else b
  | (Unlink,i) => if Nat.eqb k i then false else b
  | (Stat,_) => b end.
Lemma remove_member k i l : In k (remove Nat.eq_dec i l) <-> In k l /\ k <> i.
Proof. split; [apply in_remove|intros [H N]; now apply in_in_remove]. Qed.
Lemma mark_member k live b a : (In k live <-> b = true) ->
  (In k (mark_live live a) <-> last_mark k b a = true).
Proof.
  intros H; destruct a as [o i]; destruct o; cbn; try assumption;
    rewrite remove_member; destruct (Nat.eqb_spec k i); intuition congruence.
Qed.
Lemma last_mark_exact k p live b : (In k live <-> b = true) ->
  (In k (fold_left mark_live p live) <-> fold_left (last_mark k) p b = true).
Proof. revert live b; induction p; cbn; intros; [assumption|apply IHp; now apply mark_member]. Qed.
Definition cleanup_targets live :=
  filter (fun k => if in_dec Nat.eq_dec k live then true else false) (seq 1 100).
Theorem cleanup_members p k : In k (cleanup_targets (fold_left mark_live p [])) <->
  1 <= k <= 100 /\ fold_left (last_mark k) p false = true.
Proof.
  unfold cleanup_targets; rewrite filter_In, in_seq.
  assert (H : In k (fold_left mark_live p []) <-> fold_left (last_mark k) p false = true)
    by (apply last_mark_exact; cbn; intuition discriminate).
  destruct (in_dec Nat.eq_dec k (fold_left mark_live p [])); intuition (try discriminate; lia).
Qed.
Lemma filter_seq_sorted (pred : nat -> bool) n start : StronglySorted lt (filter pred (seq start n)).
Proof.
  revert start; induction n as [|n IH]; intro start; cbn; [constructor|].
  destruct (pred start); [constructor|]; try apply IH.
  apply Forall_forall; intros k H; apply filter_In in H as [H _]; apply in_seq in H; lia.
Qed.
Theorem cleanup_order live : StronglySorted lt (cleanup_targets live).
Proof. apply filter_seq_sorted. Qed.
