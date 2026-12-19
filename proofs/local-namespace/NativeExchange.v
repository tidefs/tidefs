(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One verified predecessor admits both names. Extensional directory rows are
   scoped by (parent, name); data, inode allocation and open handles do not
   live in these rows. Name equality models the fully resolved byte names. *)
Definition slot := (nat * nat)%type.
Definition same (a b : slot) := Nat.eqb (fst a) (fst b) && Nat.eqb (snd a) (snd b).
Lemma same_refl a : same a a = true.
Proof. unfold same; now rewrite !Nat.eqb_refl. Qed.
Lemma same_sym a b : same a b = same b a.
Proof. unfold same; now rewrite (Nat.eqb_sym (fst a)), (Nat.eqb_sym (snd a)). Qed.

Record inode := Inode { identity : nat; is_dir : bool; immutable : list nat; links : nat }.
Record view := View {
  names : slot -> option nat;
  inodes : nat -> option inode;
  allocated : nat -> bool
}.
Inductive intent := Refuse | Keep | Swap (a b : inode).
Definition classify v l r (l_under_r r_under_l : bool) :=
  match names v l, names v r with
  | Some a, Some b =>
      match inodes v a, inodes v b with
      | Some x, Some y =>
          if negb (identity x =? a) || negb (identity y =? b) then Refuse
          else if a =? b then Keep
          else if (is_dir x && r_under_l) || (is_dir y && l_under_r) then Refuse else Swap x y
      | _, _ => Refuse
      end
  | _, _ => Refuse
  end.

Definition apply_swap v l r next :=
  match next with
  | Swap a b =>
      View (fun q => if same q l then Some (identity b)
                     else if same q r then Some (identity a) else names v q)
           (inodes v) (allocated v)
  | _ => v
  end.

Theorem no_missing_binding v l r p q :
  (names v l = None \/ names v r = None) -> classify v l r p q = Refuse.
Proof. intros [L|R]; unfold classify.
  - now rewrite L.
  - rewrite R. now destruct (names v l).
Qed.

Theorem same_inode_keeps v l r a x p q :
  names v l = Some a -> names v r = Some a -> inodes v a = Some x -> identity x = a ->
  classify v l r p q = Keep /\ apply_swap v l r Keep = v.
Proof. intros L R X I; unfold classify; rewrite L, R, X, I, !Nat.eqb_refl; auto. Qed.

Theorem either_cycle_refuses v l r a b x y pl pr :
  names v l = Some a -> names v r = Some b ->
  inodes v a = Some x -> inodes v b = Some y ->
  identity x = a -> identity y = b -> a <> b ->
  (is_dir x = true /\ pr = true) \/ (is_dir y = true /\ pl = true) ->
  classify v l r pl pr = Refuse.
Proof.
  intros L R X Y I J D H. apply Nat.eqb_neq in D.
  unfold classify; rewrite L, R, X, Y, I, J, !Nat.eqb_refl, D; cbn.
  destruct H as [[A B]|[A B]]; rewrite A, B; cbn; auto. now rewrite orb_true_r.
Qed.

Theorem swap_both_bindings v l r x y : same l r = false ->
  let after := apply_swap v l r (Swap x y) in
  names after l = Some (identity y) /\ names after r = Some (identity x) /\
  (forall other, same other l = false -> same other r = false -> names after other = names v other).
Proof. intro D. cbn. rewrite !same_refl, (same_sym r l), D.
  split; [reflexivity|]. split; [reflexivity|]. intros other L R. now rewrite L, R.
Qed.

Theorem keeps_inode_allocation_and_held_data v l r next a :
  inodes (apply_swap v l r next) a = inodes v a /\
  allocated (apply_swap v l r next) a = allocated v a.
Proof. destruct next; auto. Qed.

(* In a well-formed predecessor, the immutable paths of both parents contain
   neither moved directory: exclusion of its own parent is by well-formedness;
   exclusion from the other parent is the directional check. After a swap,
   attach the unchanged relative subtree path under the other parent. *)
Theorem reparent_preserves_subtree_and_excludes_its_root
  (left right : list nat) (dl dr : nat) (tail_l tail_r : list nat) :
  ~ In dl right -> ~ In dr left ->
  firstn (length right) (right ++ dl :: tail_l) = right /\
  skipn (length right) (right ++ dl :: tail_l) = dl :: tail_l /\
  firstn (length left) (left ++ dr :: tail_r) = left /\
  skipn (length left) (left ++ dr :: tail_r) = dr :: tail_r /\
  ~ In dl (firstn (length right) (right ++ dl :: tail_l)) /\
  ~ In dr (firstn (length left) (left ++ dr :: tail_r)).
Proof.
  intros L R.
  rewrite !firstn_app, !skipn_app, !firstn_all, !skipn_all, !Nat.sub_diag.
  cbn. rewrite !app_nil_r. repeat split; assumption.
Qed.

Definition indicator (b : bool) := if b then 1 else 0.
Definition child_links (cross ldir rdir : bool) (left right : nat) :=
  if cross then (left - indicator ldir + indicator rdir, right - indicator rdir + indicator ldir)
  else (left, right).

Theorem mixed_parent_counts cross ldir rdir left right :
  2 + indicator ldir <= left -> 2 + indicator rdir <= right ->
  let next := child_links cross ldir rdir left right in
  fst next + snd next = left + right /\ 2 <= fst next /\ 2 <= snd next /\
  (cross = false -> next = (left, right)).
Proof. unfold child_links; destruct cross, ldir, rdir; cbn; intros; repeat split; try discriminate; try reflexivity; lia. Qed.

(* A replay candidate is not an authoritative mutation. Both selectors and
   full graph reproduction gate selection; no path publishes the first edit. *)
Definition recover v l r next selected exact :=
  if selected && exact then apply_swap v l r next else v.
Theorem replay_keeps_predecessor_unless_exact v l r next selected exact :
  (selected = false \/ exact = false) -> recover v l r next selected exact = v.
Proof. intros [S|E]; unfold recover.
  - now rewrite S.
  - rewrite E. now destruct selected.
Qed.
Theorem selected_swap_is_whole v l r x y : same l r = false ->
  let after := recover v l r (Swap x y) true true in
  names after l = Some (identity y) /\ names after r = Some (identity x) /\
  (forall n, inodes after n = inodes v n /\ allocated after n = allocated v n).
Proof.
  intros D; unfold recover; cbn -[apply_swap].
  pose proof (swap_both_bindings v l r x y D) as [L [R _]].
  repeat split; auto; apply keeps_inode_allocation_and_held_data.
Qed.

Print Assumptions no_missing_binding.
Print Assumptions same_inode_keeps.
Print Assumptions either_cycle_refuses.
Print Assumptions swap_both_bindings.
Print Assumptions keeps_inode_allocation_and_held_data.
Print Assumptions reparent_preserves_subtree_and_excludes_its_root.
Print Assumptions mixed_parent_counts.
Print Assumptions replay_keeps_predecessor_unless_exact.
Print Assumptions selected_swap_is_whole.
