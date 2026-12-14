(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import Reservations.
Import ListNotations.

(* Stable control log, with count = committed zero-based index + 1, or zero
   before any slot commits. Raft, not this storage rule, selects the cut. *)
Record disk := Disk { entries:list command; count:nat }.
Inductive edit := Append (suffix:list command) | Truncate (first:nat) | CommitThrough (size:nat) | Restart.
Definition persist s op := match op with
 | Append suffix => Disk (entries s ++ suffix) (count s)
 | Truncate first => if count s <=? first then Disk (firstn first (entries s)) (count s) else s
 | CommitThrough size => if (count s <=? size) && (size <=? length (entries s)) then Disk (entries s) size else s
 | Restart => s end.
Definition well s := count s <= length (entries s).
Lemma well_persist s op : well s -> well (persist s op).
Proof. unfold well. intros W. destruct op; simpl.
 - rewrite length_app; lia.
 - destruct (_ <=? _) eqn:B; auto. apply Nat.leb_le in B. simpl. rewrite length_firstn; lia.
 - destruct (_ && _) eqn:B; auto. apply andb_true_iff in B as [_ B]. now apply Nat.leb_le in B.
 - assumption. Qed.
Lemma cut_step s n op : well s -> n <= count s ->
 n <= count (persist s op) /\ firstn n (entries (persist s op)) = firstn n (entries s).
Proof. unfold well. intros W N. destruct op; simpl.
 - split; auto. rewrite firstn_app. replace (n - length (entries s)) with 0 by lia. now rewrite app_nil_r.
 - destruct (_ <=? _) eqn:B; simpl; auto. apply Nat.leb_le in B. rewrite firstn_firstn, Nat.min_l by lia. auto.
 - destruct (_ && _) eqn:B; simpl; auto. apply andb_true_iff in B as [L _]. apply Nat.leb_le in L. split; auto; lia.
 - auto. Qed.
Theorem durable_prefix s ops n : well s -> n <= count s ->
 firstn n (entries (fold_left persist ops s)) = firstn n (entries s).
Proof. revert s; induction ops; simpl; auto. intros s W N.
 destruct (cut_step s n a W N) as (L & E). now rewrite IHops by auto using well_persist. Qed.
Theorem replay_preserves_earlier_decisions s ops : well s ->
 fold_left apply_command (firstn (count s) (entries (fold_left persist ops s))) empty =
 fold_left apply_command (firstn (count s) (entries s)) empty.
Proof. intros W; rewrite durable_prefix; auto. Qed.

(* The boundary names the published records, not all physically present
   bytes. Append prepares bytes outside the boundary; reclaim comes only
   after the shorter boundary is durable. A restart ignores extra bytes. *)
Definition recover (media : list command) (published : nat) := firstn published media.
Theorem unannounced_append_is_invisible s suffix :
 recover (entries s ++ suffix) (length (entries s)) = entries s.
Proof. unfold recover. rewrite firstn_app, firstn_all, Nat.sub_diag. simpl. apply app_nil_r. Qed.
Theorem announced_truncate_preserves_committed s keep :
 count s <= keep -> count s <= length (entries s) ->
 firstn (count s) (recover (entries s) keep) = firstn (count s) (entries s).
Proof. intros H _. unfold recover. rewrite firstn_firstn, Nat.min_l by exact H. reflexivity. Qed.

(* Sizes count entries, including the genesis entry. A data reply covers
   only the part of its matched prefix the sender already knows committed.
   Never require publication of the uncommitted tail to acknowledge it. *)
Definition reply_floor window matched advertised :=
  Nat.min matched advertised - window.

Theorem filesystem_data_reply_bounds_lag window matched advertised seen applied :
  seen <= applied -> reply_floor window matched advertised <= seen ->
  Nat.min matched advertised <= applied + window.
Proof. unfold reply_floor. lia. Qed.

Theorem filesystem_data_reply_ignores_tail window advertised matched extra :
  advertised <= matched ->
  reply_floor window (matched + extra) advertised = reply_floor window matched advertised.
Proof. unfold reply_floor. lia. Qed.

(* One stream of already committed data: between one success and the
   next, the leader can send one more batch. Retries match the same range. *)
Theorem filesystem_next_batch_bounded window matched advertised seen applied batch :
  matched <= advertised -> seen <= applied ->
  reply_floor window matched advertised <= seen -> batch <= window ->
  matched + batch <= applied + 2 * window.
Proof. unfold reply_floor. lia. Qed.

Module AcknowledgedCut.
(* One stable roster, one failure scenario, one exact log prefix. A seat
   qualifies if an append there would leave a complete path to the bytes
   after this cut. This is not a test of the seat's local commit cursor. *)
Section Roster.
Variable survives : nat -> bool.
Definition broken := filter (fun i => negb (survives i)).
Definition intact := filter survives.

Lemma counts xs : length (broken xs) + length (intact xs) = length xs.
Proof.
  unfold broken, intact. induction xs as [|i xs IH]; simpl; auto.
  destruct (survives i); simpl; lia.
Qed.

Lemma take n (xs : list nat) : NoDup xs -> n <= length xs ->
  exists ys, NoDup ys /\ incl ys xs /\ length ys = n.
Proof.
  intros D. revert n. induction D as [|i xs N D IH]; intros n L.
  - exists []. simpl in *. repeat split; auto using incl_refl, NoDup_nil; lia.
  - destruct n as [|n].
    + exists []. repeat split; auto using incl_nil_l, NoDup_nil.
    + simpl in L. destruct (IH n ltac:(lia)) as (ys & U & I & E).
      exists (i :: ys). split; [constructor; [intro B; exact (N (I i B))|auto]|].
      split; [apply incl_cons; [now left|now apply incl_tl]|simpl; lia].
Qed.

Lemma none xs : intact (broken xs) = [].
Proof.
  unfold intact, broken. induction xs as [|i xs IH]; simpl; auto.
  destruct (survives i) eqn:B; simpl; auto. rewrite B. exact IH.
Qed.

(* Any q distinct seats might have supplied the append replies. The
   worst set takes all possible broken paths first. *)
Theorem every_set seats q needed : NoDup seats -> q <= length seats ->
  ((forall replies, NoDup replies -> incl replies seats -> q <= length replies ->
      needed <= length (intact replies)) <->
   needed <= q - length (broken seats)).
Proof.
  intros D Q. split.
  - intro All. pose proof (counts seats).
    destruct (take (q - length (broken seats)) (intact seats)
      (NoDup_filter _ D) ltac:(lia)) as (ys & U & I & L).
    assert (S : incl (broken seats ++ ys) seats).
    { apply incl_app; [apply incl_filter|]. eapply incl_tran; [exact I|apply incl_filter]. }
    assert (F : NoDup (broken seats ++ ys)).
    { apply NoDup_app; [apply NoDup_filter, D|exact U|].
      intros i B E. apply filter_In in B as [_ N]. specialize (I i E).
      apply filter_In in I as [_ P]. rewrite P in N. discriminate. }
    specialize (All _ F S). rewrite length_app in All.
    pose proof (none seats) as Z. pose proof (counts ys).
    unfold intact in *. rewrite filter_app, Z in All. simpl in All. lia.
  - intros N replies R I Q'.
    assert (B : length (broken replies) <= length (broken seats)).
    { apply NoDup_incl_length; [apply NoDup_filter, R|].
      intros i H. apply filter_In in H as [M E]. apply filter_In. auto. }
    pose proof (counts replies). lia.
Qed.
End Roster.
Print Assumptions every_set.
End AcknowledgedCut.
