(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Bool.Bool.
Import ListNotations.

Section Checkpoint.
Context {Row : Type}.

(* The owner establishes a complete edit from one installed predecessor.
   A retained segment is the exact ordered predecessor slice, and a changed
   segment gets the same fallible staging as the full writer. The final
   superblock and snapshot suffix are changed segments too. The model assumes
   authenticated interval boundaries and does not model receipts or hashing. *)
Inductive segment :=
| Keep (prior live : list Row)
| Replace (staged : option (list Row)).

Definition complete (s : segment) : Prop :=
  match s with
  | Keep prior live => prior = live
  | Replace _ => True
  end.

Definition scoped (s : segment) : option (list Row) :=
  match s with
  | Keep prior _ => Some prior
  | Replace staged => staged
  end.

Definition full (s : segment) : option (list Row) :=
  match s with
  | Keep _ live => Some live
  | Replace staged => staged
  end.

Fixpoint assemble (emit : segment -> option (list Row)) (runs : list segment) : option (list Row) :=
  match runs with
  | [] => Some []
  | s :: tail =>
      match emit s, assemble emit tail with
      | Some rows, Some rest => Some (rows ++ rest)
      | _, _ => None
      end
  end.

Theorem complete_edit_preserves_order_and_refusal runs :
  Forall complete runs -> assemble scoped runs = assemble full runs.
Proof.
  intro H. induction H as [|s tail Sound Complete IH].
  - reflexivity.
  - cbn [assemble]. rewrite IH.
    destruct s as [prior live | staged]; cbn [complete scoped full] in *.
    + now rewrite Sound.
    + reflexivity.
Qed.

Theorem any_required_run_can_refuse runs :
  In (Replace None) runs -> assemble scoped runs = None.
Proof.
  induction runs as [|s tail IH]; cbn [In assemble]; intros Found.
  - contradiction.
  - destruct Found as [-> | Found].
    + reflexivity.
    + rewrite (IH Found). destruct (scoped s); reflexivity.
Qed.

(* Binding the edit to an already authenticated root is separate from
   the runtime's one selector. Uncertain selection returns no publication
   to install; the owner still has to fence and recover. *)
Inductive selection := NotSelected | Uncertain | Selected.

Definition returned (same_predecessor : bool) (outcome : selection) runs :=
  match same_predecessor, outcome with
  | true, Selected => assemble scoped runs
  | _, _ => None
  end.

Theorem returned_root_has_the_whole_transcript same outcome runs rows :
  Forall complete runs -> returned same outcome runs = Some rows ->
  same = true /\ outcome = Selected /\ assemble full runs = Some rows.
Proof.
  intros Complete Published. destruct same, outcome; cbn [returned] in Published;
    try discriminate. rewrite (complete_edit_preserves_order_and_refusal runs Complete) in Published.
  auto.
Qed.
End Checkpoint.

Print Assumptions complete_edit_preserves_order_and_refusal.
Print Assumptions any_required_run_can_refuse.
Print Assumptions returned_root_has_the_whole_transcript.

(* One predecessor pack contributes one row, irrespective of how many
   members survive. The successor may split that row at a deletion or a
   newly nonempty file. A held file is not a deletion. *)
Section Membership.
Context {Member : Type}.
Variable survives : Member -> bool.

Theorem pack_survivors_in_order left target right :
  filter survives (left ++ target :: right) =
  filter survives left ++ (if survives target then [target] else []) ++ filter survives right.
Proof.
  rewrite filter_app. cbn. now destruct (survives target).
Qed.

Theorem sole_removal_preserves_other_members left target right :
  survives target = false ->
  filter survives (left ++ target :: right) = filter survives left ++ filter survives right.
Proof. intro H. rewrite pack_survivors_in_order, H. reflexivity. Qed.

Theorem held_replacement_still_has_a_member left target right :
  survives target = true -> In target (filter survives (left ++ target :: right)).
Proof. intro H. apply filter_In. split; [apply in_or_app; right; now left|exact H]. Qed.

(* The predecessor allocation bit is cleared only for a removed inode.
   A distinct live inode keeps its earlier bit, even within the same word. *)
Definition clear_bit (bits : nat -> bool) (removed i : nat) :=
  if Nat.eq_dec removed i then false else bits i.

Theorem removal_preserves_other_bits bits removed i :
  removed <> i -> clear_bit bits removed i = bits i.
Proof. intro H. unfold clear_bit. now destruct (Nat.eq_dec removed i). Qed.

Theorem removed_bit_is_clear bits removed : clear_bit bits removed removed = false.
Proof. unfold clear_bit. now destruct (Nat.eq_dec removed removed). Qed.
End Membership.

Print Assumptions pack_survivors_in_order.
Print Assumptions sole_removal_preserves_other_members.
Print Assumptions held_replacement_still_has_a_member.
Print Assumptions removal_preserves_other_bits.
Print Assumptions removed_bit_is_clear.

(* A previously absent extent map has an empty predecessor interval.
   A known following run, or the superblock at the tail, fixes the cut.
   Consecutive insertions share the cut and are emitted in inode order. *)
Section NewExtent.
Context {Row : Type}.

Definition insert_before (left new right : list Row) := left ++ new ++ right.

Theorem new_extent_keeps_neighbors (left new right : list Row) :
  assemble scoped [Keep left left; Replace (Some new); Keep right right] =
  Some (insert_before left new right).
Proof. cbn. now rewrite app_nil_r. Qed.

Theorem consecutive_new_extents (left a b right : list Row) :
  insert_before left a (b ++ right) = insert_before left (a ++ b) right.
Proof. unfold insert_before. now rewrite app_assoc with (l := a). Qed.
End NewExtent.
Print Assumptions new_extent_keeps_neighbors.
Print Assumptions consecutive_new_extents.

(* The allocated suffix belongs to the same group as its parent edits.
   Distinguish an uncaptured key from a captured absence. A later write,
   timestamp, or link count change must not replace the first observation. *)
Module BirthHistory.
Section Before.
Context {RecordValue : Type}.
Definition remember (prior : option (option RecordValue)) (live : option RecordValue) :=
  match prior with None => Some live | Some _ => prior end.
Definition restore (prior : option (option RecordValue)) (live : option RecordValue) :=
  match prior with None => live | Some before => before end.

Theorem first_observation_owns_rollback original first last :
  restore (remember (remember None original) first) last = original.
Proof. reflexivity. Qed.

Theorem absent_only_on_birth before current :
  remember (remember None before) current = Some None <-> before = None.
Proof. cbn. split; intro H; [now inversion H | now subst]. Qed.

(* A clean refusal undoes only the projection made for this attempt.
   Selection consumes the old map; uncertainty confers no readable view. *)
Definition map_after (outcome : selection) (before proposed : option RecordValue) :=
  match outcome with
  | NotSelected => Some before
  | Selected => Some proposed
  | Uncertain => None
  end.
Theorem refusal_and_retry before first last :
  map_after NotSelected before first = Some before /\
  map_after Selected before last = Some last /\
  map_after Uncertain before first = None.
Proof. auto. Qed.
End Before.

(* Check the actual sorted IDs, not just the count. next is exclusive.
   `occupied` includes all prior bindings as well as the allocation bit. *)
Fixpoint consume (occupied : nat -> bool) (next : nat) (ids : list nat) : option nat :=
  match ids with
  | [] => Some next
  | id :: more => if Nat.eqb id next && negb (occupied id)
                  then consume occupied (S next) more else None
  end.

Theorem exact_suffix occupied ids first last :
  consume occupied first ids = Some last ->
  ids = seq first (length ids) /\ last = first + length ids /\
  Forall (fun id => occupied id = false) ids.
Proof.
  revert first. induction ids as [|id ids IH]; intros first OK; cbn in OK.
  - inversion OK. rewrite Nat.add_0_r. repeat split; constructor.
  - destruct (Nat.eqb id first) eqn:E; cbn in OK; [|discriminate].
    destruct (occupied id) eqn:H; cbn in OK; [discriminate|].
    apply Nat.eqb_eq in E. subst id.
    destruct (IH _ OK) as [Order [Limit Clear]].
    cbn. rewrite Nat.add_succ_r. split; [now f_equal|].
    split; [exact Limit|now constructor].
Qed.

Definition allocated (old : nat -> bool) (ids : list nat) (i : nat) :=
  if in_dec Nat.eq_dec i ids then true else old i.
Theorem suffix_bits old ids i :
  (In i ids -> allocated old ids i = true) /\
  (~ In i ids -> allocated old ids i = old i).
Proof. unfold allocated. destruct (in_dec Nat.eq_dec i ids); intuition. Qed.

(* The imported prefix excludes extent rows. The new inode objects can
   pack several zero-length files. Maps remain downstream of every name. *)
Theorem namespace_before_maps {Row : Type} (names fresh maps other : list Row) :
  assemble scoped [Keep names names; Replace (Some fresh); Keep maps maps; Replace (Some other)] =
  Some ((names ++ fresh) ++ (maps ++ other)).
Proof. cbn. now rewrite app_nil_r, app_assoc. Qed.
End BirthHistory.
Print Assumptions BirthHistory.first_observation_owns_rollback.
Print Assumptions BirthHistory.absent_only_on_birth.
Print Assumptions BirthHistory.refusal_and_retry.
Print Assumptions BirthHistory.exact_suffix.
Print Assumptions BirthHistory.suffix_bits.
Print Assumptions BirthHistory.namespace_before_maps.

(* Removing a name and withdrawing an inode are distinct. A new number
   issued and withdrawn between two selections is a hole, not a row
   carried from a predecessor. The selected binding includes the exact
   inode and any directory and map, not a transaction-wide version. *)
Module LastReference.
Definition withdraw (links : nat) (held : bool) := Nat.eqb links 0 && negb held.
Theorem withdrawal_needs_both links held :
  withdraw links held = true <-> links = 0 /\ held = false.
Proof. unfold withdraw. now rewrite andb_true_iff, Nat.eqb_eq, negb_true_iff. Qed.

Inductive Edit := Keep | Erase | Issue | Hole.
Definition classify (prior live removed : bool) : option Edit :=
  match prior, live, removed with
  | true, true, false => Some Keep
  | true, false, true => Some Erase
  | false, true, false => Some Issue
  | false, false, true => Some Hole
  | _, _, _ => None
  end.
Definition expects (e : Edit) := match e with Keep | Erase => true | _ => false end.
Definition occupied (e : Edit) := match e with Keep | Issue => true | _ => false end.
Definition advance (next : nat) (e : Edit) := if expects e then next else S next.
Theorem exact_membership p l r e :
  classify p l r = Some e -> expects e = p /\ occupied e = l /\ negb l = r.
Proof. destruct p,l,r; cbn; intro H; inversion H; auto. Qed.
Theorem no_silent_hole p : classify p false false = None.
Proof. destruct p; reflexivity. Qed.
Theorem withdrawn_birth next :
  classify false false true = Some Hole /\ occupied Hole = false /\ advance next Hole = S next.
Proof. auto. Qed.

Section Custody.
Context {Binding : Type}.
Definition split (released : bool) (old : option Binding) :=
  if released then (None, old) else (old, None).
Definition rejoin (s : option Binding * option Binding) :=
  match fst s with None => snd s | Some b => Some b end.
Definition complete (outcome : selection) (s : option Binding * option Binding) :=
  match outcome with
  | NotSelected => Some (rejoin s)
  | Selected => Some (fst s)
  | Uncertain => None
  end.
Theorem one_custodian released old :
  fst (split released old) = None \/ snd (split released old) = None.
Proof. destruct released; auto. Qed.
Theorem group_abort released old : complete NotSelected (split released old) = Some old.
Proof. destruct released, old; reflexivity. Qed.
Theorem selection_or_loss old :
  complete Selected (split true old) = Some None /\ complete Uncertain (split true old) = None.
Proof. auto. Qed.
End Custody.
End LastReference.
Print Assumptions LastReference.withdrawal_needs_both.
Print Assumptions LastReference.exact_membership.
Print Assumptions LastReference.no_silent_hole.
Print Assumptions LastReference.withdrawn_birth.
Print Assumptions LastReference.one_custodian.
Print Assumptions LastReference.group_abort.
Print Assumptions LastReference.selection_or_loss.

(* The walker and the owner can both nominate marker checks. A group can
   cancel only its own addition, never the older worker's pending item. *)
Module OrphanChange.
Definition add (present : bool) := (true, negb present).
Definition rollback (entry : bool * bool) := fst entry && negb (snd entry).
Theorem cancel_exact before : rollback (add before) = before.
Proof. destruct before; reflexivity. Qed.
Theorem failed_last_close pending :
  rollback (add true) = true /\ rollback (add pending) = pending.
Proof. split; apply cancel_exact. Qed.
Theorem successful_close_only_if_unheld linked held :
  LastReference.withdraw linked held = true -> linked = 0 /\ held = false.
Proof. apply LastReference.withdrawal_needs_both. Qed.
End OrphanChange.
Print Assumptions OrphanChange.cancel_exact.
Print Assumptions OrphanChange.failed_last_close.

(* Validate every issued ID even if no object survives for it. Never use
   the number of survivors as a cursor, nor reissue a consumed hole. *)
Module IssuedHoles.
Theorem suffix_with_holes old ids first last (live : nat -> bool) :
  BirthHistory.consume old first ids = Some last ->
  last = first + length ids /\
  forall i, In i ids ->
    BirthHistory.allocated old (filter live ids) i = live i.
Proof.
  intro H. destruct (BirthHistory.exact_suffix old ids first last H) as [_ [End Clear]].
  split; [exact End|]. intros i Issued.
  rewrite Forall_forall in Clear. specialize (Clear i Issued).
  destruct (BirthHistory.suffix_bits old (filter live ids) i) as [Yes No].
  destruct (live i) eqn:E.
  - apply Yes. apply filter_In. auto.
  - rewrite No; [exact Clear|]. intro Member. apply filter_In in Member.
    destruct Member as [_ Live]. congruence.
Qed.
End IssuedHoles.
Print Assumptions IssuedHoles.suffix_with_holes.
