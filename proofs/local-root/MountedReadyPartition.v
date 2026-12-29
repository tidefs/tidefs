(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The owner has proved distinct, same-size, singly linked overwrites.
   A verified installation and an unspent buffered grant are disjoint.
   The admission interval is NOT a test for membership in a root. *)
Module MountedReadyPartition.
Record Row := Edit { base : nat; first : nat; last : nat; ticks : nat;
                     inherited : nat; charge : nat; installed : bool }.
Definition fits issued (r : Row) :=
  base r < first r /\ first r <= last r /\ inherited r <= ticks r /\
  (inherited r = 0 -> issued < first r) /\
  (ticks r = inherited r -> last r <= issued) /\
  (inherited r < ticks r -> issued + (ticks r - inherited r) <= last r).
Definition obligation epoch r := if installed r then epoch else S epoch.
Definition covered (verified : bool) done need := verified && (need <=? done).
Definition recover (posted : bool) r := if posted && installed r then last r else base r.
Theorem earlier_is_not_coverage epoch ready pending :
  installed ready = true -> installed pending = false ->
  last pending <= last ready ->
  covered true epoch (obligation epoch ready) = true /\
  covered true epoch (obligation epoch pending) = false /\
  recover true ready = last ready /\ recover true pending = base pending.
Proof. intros A B _. unfold covered, obligation, recover. rewrite A, B.
  cbn [andb]. rewrite Nat.leb_refl. repeat split. apply Nat.leb_gt. lia.
Qed.
Theorem failure_not_coverage g h : covered false g h = false.
Proof. reflexivity. Qed.
Theorem refusal_unchanged r : recover false r = base r.
Proof. reflexivity. Qed.
Definition frontier epoch rows := fold_right Nat.max epoch (map (obligation epoch) rows).
Theorem global_requires_every_row epoch rows r done :
  In r rows -> covered true done (frontier epoch rows) = true ->
  covered true done (obligation epoch r) = true.
Proof. unfold covered, frontier. simpl. rewrite !Nat.leb_le.
  induction rows as [|x xs IH]; simpl; [tauto|].
  intros [E|H] K.
  - subst r. eapply Nat.le_trans; [apply Nat.le_max_l | exact K].
  - apply IH; [exact H |]. eapply Nat.le_trans; [apply Nat.le_max_r | exact K].
Qed.
Fixpoint cost (f : Row -> nat) (rows : list Row) :=
  match rows with nil => 0 | cons r rs => f r + cost f rs end.
Definition deferred r := negb (installed r).
Theorem exact_split f rows :
  cost f (filter installed rows) + cost f (filter deferred rows) = cost f rows.
Proof. induction rows as [|r rs IH]; simpl; [reflexivity|].
  unfold deferred in *. destruct (installed r); simpl; lia.
Qed.
Definition fresh r := ticks r - inherited r.
Theorem no_second_charge rows :
  Forall (fun r => inherited r <= ticks r) rows ->
  cost ticks rows = cost inherited rows + cost fresh rows.
Proof. intro H. induction H; simpl; unfold fresh in *; lia. Qed.

(* Membership precedes the observer iff the first registration of the
   key has a rank at most the observer's cut. A later write on that key
   does not change this rank. Only the moved keys can delay the wait. *)
Definition waits_for cut (ranks : list nat) := exists k, In k ranks /\ k <= cut.
Definition minimum k ranks := fold_right Nat.min k ranks.
Theorem move_only_intersecting cut k ks :
  waits_for cut (k :: ks) <-> minimum k ks <= cut.
Proof.
  unfold waits_for, minimum. induction ks as [|x xs IH].
  - simpl. split.
    + intros [y [[E|H] K]]; [lia | contradiction].
    + intros. exists k. auto.
  - simpl in *. rewrite Nat.min_le_iff. rewrite <- IH. firstorder subst; auto.
Qed.
Theorem later_key_cannot_extend first_wait late_wait new_key :
  first_wait < new_key -> new_key <= late_wait ->
  ~waits_for first_wait (new_key :: nil) /\ waits_for late_wait (new_key :: nil).
Proof. rewrite !move_only_intersecting. unfold minimum. simpl. lia. Qed.
Print Assumptions move_only_intersecting.
Print Assumptions later_key_cannot_extend.

(* Advance semantic generations even when the last installed version is
   older than the root. Preserve every per-file version verbatim. *)
Definition select_generation prior highest := Nat.max (S prior) highest.
Definition next_generation selected issued := Nat.max (S selected) issued.
Definition carry r := Edit (base r) (first r) (last r) (ticks r) (ticks r) (charge r) false.
Theorem strict_progress prior highest issued :
  prior < select_generation prior highest /\
  highest <= select_generation prior highest /\
  select_generation prior highest < next_generation (select_generation prior highest) issued /\
  issued <= next_generation (select_generation prior highest) issued.
Proof. unfold select_generation, next_generation. lia. Qed.
Theorem repeated_handoff epoch issued selected r :
  fits issued r -> last r <= issued -> 0 < ticks r ->
  fits (next_generation selected issued) (carry r) /\ fresh (carry r) = 0 /\
  last (carry r) = last r /\ charge (carry r) = charge r /\
  covered true (S epoch) (obligation (S epoch) (carry r)) = false.
Proof. unfold fits, next_generation, fresh, obligation, covered, carry.
  cbn [installed andb inherited base first last ticks charge].
  intros; repeat split; try lia. apply Nat.leb_gt. lia.
Qed.
Print Assumptions earlier_is_not_coverage.
Print Assumptions global_requires_every_row.
Print Assumptions exact_split.
Print Assumptions no_second_charge.
Print Assumptions strict_progress.
Print Assumptions repeated_handoff.
(* The compact witness omits the already known scoped names and the
   offsets implied by the raw frame. Reject a different shape before
   dropping these fields. A position includes owner, roster, length,
   checksum and physical birth, independently for parent and leaf. *)
Section CompleteGraph.
Context {Position : Type}.
Record Frame := Bound { name : nat; segment : nat; start : nat;
                        payload : nat; position : Position }.
Definition ordinary key header f := name f = key /\ segment f = 0 /\
                                    payload f = start f + header.
Definition compact f := (start f, position f).
Theorem compact_exact key header a b :
  ordinary key header a -> ordinary key header b -> compact a = compact b -> a = b.
Proof. destruct a,b; unfold ordinary, compact; simpl.
  intros (A & B & C) (D & E & F) G. inversion G; subst; reflexivity.
Qed.
Theorem graph_exact leaf parent header la lb pa pb :
  ordinary leaf header la -> ordinary leaf header lb ->
  ordinary parent header pa -> ordinary parent header pb ->
  (compact la, compact pa) = (compact lb, compact pb) -> la = lb /\ pa = pb.
Proof. intros A B C D H. split.
  - eapply compact_exact; [exact A | exact B | exact (f_equal fst H)].
  - eapply compact_exact; [exact C | exact D | exact (f_equal snd H)].
Qed.
End CompleteGraph.

(* One already admitted drain. The required inode is a member, not the
   first sorted row. No individual row is deemed joined on refusal. *)
Definition joined r := Edit (base r) (first r) (last r) (ticks r)
                            (inherited r) (charge r) true.
Definition group_cut (exact : bool) rows := if exact then map joined rows else rows.
Theorem shared_reply_covers_target rows r :
  In r rows -> In (joined r) (group_cut true rows) /\
  recover true (joined r) = last r /\ recover false (joined r) = base r.
Proof. intro H. split; [apply in_map; assumption | split; reflexivity]. Qed.
Theorem group_no_recharge rows :
  cost charge (group_cut true rows) = cost charge rows /\
  cost ticks (group_cut true rows) = cost ticks rows /\ group_cut false rows = rows.
Proof. induction rows as [|r rs IH]; simpl; [auto|].
  destruct IH as (H & K & _). unfold group_cut in *. simpl in *. now rewrite H,K.
Qed.
Theorem unavailable_peer_preserves_group ready rows r :
  In r rows -> ready r = false -> group_cut (forallb ready rows) rows = rows.
Proof. intros A B. destruct (forallb ready rows) eqn:E; [|reflexivity].
  rewrite forallb_forall in E. specialize (E r A); congruence.
Qed.
Print Assumptions graph_exact.
Print Assumptions shared_reply_covers_target.
Print Assumptions unavailable_peer_preserves_group.
Print Assumptions group_no_recharge.
End MountedReadyPartition.

(* Same-version mtime and ctime belong to write acceptance. A separate
   metadata operation is a real constraint: it is not proof of a later
   buffered overwrite and cannot be dropped from the cut. *)
Module WriteStamp.
Inductive Effect := Empty | ExistingHole | Recorded.
Definition admission e := match e with Recorded => 1 | _ => 0 end.
Definition handle e := match e with ExistingHole => 1 | _ => 0 end.
Definition stamps e := admission e + handle e.
Definition writes e := match e with Empty => 0 | _ => 1 end.
Theorem exactly_once e : stamps e = writes e.
Proof. destruct e; reflexivity. Qed.
Definition pure (edits metadata : nat) := Nat.eqb edits metadata.
Theorem recorded_prefix n : pure (S n) (n + stamps Recorded) = true.
Proof. unfold stamps, admission, handle, pure. apply Nat.eqb_eq. lia. Qed.
Theorem independent_metadata_is_not_a_write n m : 0 < m ->
  pure (S n) (n + stamps Recorded + m) = false.
Proof. unfold stamps, admission, handle, pure. intro H. apply Nat.eqb_neq. lia. Qed.
Print Assumptions exactly_once.
Print Assumptions recorded_prefix.
Print Assumptions independent_metadata_is_not_a_write.
End WriteStamp.
