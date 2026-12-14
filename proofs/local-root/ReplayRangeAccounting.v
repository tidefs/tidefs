From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Inductive Kind := Hole | Unwritten | Data.
Definition counted (k : Kind) := match k with Data => 1 | _ => 0 end.
Definition reserved (k : Kind) := match k with Unwritten => 1 | _ => 0 end.
Definition overlay (selected : nat -> bool) (old : nat -> Kind) (i : nat) :=
  if selected i then Data else old i.
Fixpoint measure (weight : Kind -> nat) (count : nat) (file : nat -> Kind) :=
  match count with O => 0 | S n => weight (file n) + measure weight n file end.

Lemma range_data_growth : forall n old selected,
  measure counted n (overlay selected old) = measure counted n old +
  measure (fun k => match k with Data => 0 | _ => 1 end) n
    (fun i => if selected i then old i else Data).
Proof.
  induction n; intros; simpl; auto.
  rewrite IHn. unfold overlay at 1. destruct (selected n), (old n); simpl; lia.
Qed.

Lemma range_reservation_conversion : forall n old selected,
  measure reserved n old = measure reserved n (overlay selected old) +
  measure reserved n (fun i => if selected i then old i else Data).
Proof.
  induction n; intros; simpl; auto.
  pose proof (IHn old selected). unfold overlay at 1.
  destruct (selected n), (old n); simpl; lia.
Qed.

Lemma overlapping_writes_count_once : forall old a b i,
  overlay b (overlay a old) i = overlay (fun j => a j || b j) old i.
Proof. intros. unfold overlay. destruct (a i), (b i); reflexivity. Qed.

Print Assumptions range_data_growth.
Print Assumptions range_reservation_conversion.
Print Assumptions overlapping_writes_count_once.

(* An admitted shrink drops the entire allocated suffix. EOF does not bound
   the predecessor's unwritten reservations. The replay uses the same cut. *)
Definition shrink (staged : bool) (old_eof new_eof : nat) (old : nat -> Kind) i :=
  if staged && (new_eof <? old_eof) && (new_eof <=? i) then Hole else old i.

Lemma shrink_releases_reservations_past_old_eof old old_eof new_eof i :
  new_eof < old_eof -> old_eof <= i ->
  shrink true old_eof new_eof old i = Hole.
Proof.
  intros Cut Past; unfold shrink; cbn [andb].
  assert (new_eof <= i) as InSuffix by lia.
  now rewrite (proj2 (Nat.ltb_lt _ _) Cut), (proj2 (Nat.leb_le _ _) InSuffix).
Qed.

Lemma shrink_preserves_prefix staged old old_eof new_eof i :
  i < new_eof -> shrink staged old_eof new_eof old i = old i.
Proof. intros H; unfold shrink; now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r. Qed.

Lemma refused_or_nonshrinking_request_keeps_charges staged old old_eof new_eof i :
  staged = false \/ old_eof <= new_eof -> shrink staged old_eof new_eof old i = old i.
Proof.
  intros [-> | H]; [reflexivity |].
  unfold shrink. now rewrite (proj2 (Nat.ltb_ge _ _) H), !andb_false_r.
Qed.

Lemma shrink_replay_does_not_release_twice staged old old_eof new_eof i :
  shrink staged old_eof new_eof (shrink staged old_eof new_eof old) i =
  shrink staged old_eof new_eof old i.
Proof. unfold shrink; now destruct (staged && (new_eof <? old_eof) && (new_eof <=? i)). Qed.

Print Assumptions shrink_releases_reservations_past_old_eof.
Print Assumptions shrink_preserves_prefix.
Print Assumptions refused_or_nonshrinking_request_keeps_charges.
Print Assumptions shrink_replay_does_not_release_twice.

(* An explicit same-EOF truncate selects a new allocation map without
   replacing the inode's content. No ordinary metadata update implies it. *)
Definition truncate_current_allocation (selected : bool) eof (old : nat -> Kind) i :=
  if selected && (eof <=? i) then Hole else old i.

Lemma same_eof_truncate_releases_reserved_tail eof old i :
  eof <= i -> truncate_current_allocation true eof old i = Hole.
Proof. intros H; unfold truncate_current_allocation; now rewrite (proj2 (Nat.leb_le _ _) H). Qed.

Lemma same_eof_truncate_preserves_prefix selected eof old i :
  i < eof -> truncate_current_allocation selected eof old i = old i.
Proof. intros H; unfold truncate_current_allocation; now rewrite (proj2 (Nat.leb_gt _ _) H), andb_false_r. Qed.

Lemma unselected_same_eof_truncate_preserves_allocation eof old i :
  truncate_current_allocation false eof old i = old i.
Proof. reflexivity. Qed.

Print Assumptions same_eof_truncate_releases_reserved_tail.
Print Assumptions same_eof_truncate_preserves_prefix.
Print Assumptions unselected_same_eof_truncate_preserves_allocation.

(* Selecting the same-EOF edit changes the inode's mutation times even
   when no reservation needs to be released. It does not change content. *)
Record same_eof_inode := SameEOF {
  content_birth : nat;
  atime : nat;
  mtime : nat;
  ctime : nat
}.

Definition truncate_current_inode (selected : bool) now old :=
  if selected then SameEOF (content_birth old) (atime old) now
    (Nat.max now (S (ctime old)))
  else old.

Lemma same_eof_truncate_updates_mutation_times now old :
  let new := truncate_current_inode true now old in
  content_birth new = content_birth old /\ atime new = atime old /\
  mtime new = now /\ ctime old < ctime new.
Proof. simpl; intuition lia. Qed.

Lemma unselected_same_eof_truncate_preserves_inode now old :
  truncate_current_inode false now old = old.
Proof. reflexivity. Qed.

Print Assumptions same_eof_truncate_updates_mutation_times.
Print Assumptions unselected_same_eof_truncate_preserves_inode.

(* A changing EOF and its default mutation times are selected together.
   An explicit metadata value, when supplied, takes precedence. *)
Definition truncate_resize selected (old : nat * same_eof_inode) size birth now
    (explicit_mtime explicit_ctime : option nat) :=
  if selected : bool then
    (size, SameEOF birth (atime (snd old))
      (match explicit_mtime with Some t => t | None => now end)
      (match explicit_ctime with Some t => t | None => Nat.max now (S (ctime (snd old))) end))
  else old.

Lemma resize_selects_eof_and_mutation_times old size birth now :
  truncate_resize true old size birth now None None =
    (size, SameEOF birth (atime (snd old)) now (Nat.max now (S (ctime (snd old))))).
Proof. reflexivity. Qed.

Lemma resize_preserves_explicit_times old size birth now m c :
  truncate_resize true old size birth now (Some m) (Some c) =
    (size, SameEOF birth (atime (snd old)) m c).
Proof. reflexivity. Qed.

Lemma refused_resize_preserves_eof_and_times old size birth now m c :
  truncate_resize false old size birth now m c = old.
Proof. reflexivity. Qed.

Print Assumptions resize_selects_eof_and_mutation_times.
Print Assumptions resize_preserves_explicit_times.
Print Assumptions refused_resize_preserves_eof_and_times.
