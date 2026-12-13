(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.
Import ListNotations.

(* Rows are in inode order. The suffix represents the same independently
   assembled extents, superblock, and snapshots. Each provider either returns
   every ordered content entry for that inode or refuses the transaction.
   These are logical entries; the existing encoder and Pool seal are outside
   this model. *)
Section Construction.
  Context {Row Entry : Type}.
  Variable content : Row -> option (list Entry).
  Variable metadata : Row -> list Entry.

  Fixpoint collect (rows : list Row) : option (list (list Entry)) :=
    match rows with
    | [] => Some []
    | row :: rest =>
        match content row, collect rest with
        | Some entries, Some tail => Some (entries :: tail)
        | _, _ => None
        end
    end.

  Definition separate rows suffix :=
    match collect rows with
    | Some bodies => Some (concat (map (fun p => fst p ++ metadata (snd p))
                                       (combine bodies rows)) ++ suffix)
    | None => None
    end.

  Fixpoint fused rows suffix : option (list Entry) :=
    match rows with
    | [] => Some suffix
    | row :: rest =>
        match content row, fused rest suffix with
        | Some entries, Some tail => Some (entries ++ metadata row ++ tail)
        | _, _ => None
        end
    end.

  Theorem fused_preserves_exact_order_and_refusal :
    forall rows suffix, fused rows suffix = separate rows suffix.
  Proof.
    induction rows as [|row rest IH]; intros suffix.
    - reflexivity.
    - cbn [fused]. rewrite IH. unfold separate. cbn [collect].
      destruct (content row), (collect rest); simpl; try reflexivity.
      repeat rewrite app_assoc. reflexivity.
  Qed.

  Theorem missing_content_refuses_the_whole_transaction :
    forall rows suffix row, In row rows -> content row = None ->
      fused rows suffix = None.
  Proof.
    induction rows as [|head rest IH]; intros suffix row Hin Hmissing;
      simpl in Hin; [contradiction|]. simpl. destruct Hin as [<-|Hin].
    - rewrite Hmissing. reflexivity.
    - rewrite (IH suffix row Hin Hmissing). destruct (content head); reflexivity.
  Qed.
End Construction.

(* A successful checksum/role/key comparison supplies the same inode evidence
   to both decisions. Dirty content still goes through the receipt reader;
   dirty inode metadata must still be written even if its old bytes match. *)
Definition retain_inode (dirty matched : bool) := andb (negb dirty) matched.
Definition inherit_content (dirty matched dirty_body : bool) :=
  andb (negb dirty_body) (retain_inode dirty matched).

Theorem one_comparison_preserves_both_decisions : forall dirty matched dirty_body,
  (retain_inode dirty matched, inherit_content dirty matched dirty_body) =
  (if dirty then false else matched,
   if orb dirty dirty_body then false else matched).
Proof. destruct dirty, matched, dirty_body; reflexivity. Qed.

Print Assumptions fused_preserves_exact_order_and_refusal.
Print Assumptions missing_content_refuses_the_whole_transaction.
Print Assumptions one_comparison_preserves_both_decisions.

(* The role-5 run between one checked content entry and its owning inode.
   A gap has no slot. None is a validated explicit hole. Real slots are
   ordered by absolute file index, not by their position in this list.
   [key] already binds the dataset and inode. No injectivity is assumed. *)
Module ChunkProjection.
Record chunk := Ref {
  slot : nat; birth : nat; bytes : nat; checksum : nat; receipt : nat
}.

Section File.
Context {Key : Type} (key : nat -> nat -> Key).

Definition emit (c : option chunk) : list (Key * nat) :=
  match c with
  | None => []
  | Some x => [(key (birth x) (slot x), checksum x)]
  end.

(* Each page has an expected logical image, even if the current read of
   that page fails. A successful read must authenticate exactly this image.
   Binary splits also model a prefix and suffix of a wider directory. *)
Inductive page :=
| Leaf (readable : bool) (rows : list (option chunk))
| Branch (readable : bool) (left_count : nat) (l r : page).

Fixpoint flat (p : page) : list (option chunk) :=
  match p with
  | Leaf _ rows => rows
  | Branch _ _ l r => flat l ++ flat r
  end.

Definition run p := flat_map emit (flat p).

Lemma run_branch ok n l r : run (Branch ok n l r) = run l ++ run r.
Proof. unfold run. cbn [flat]. apply flat_map_app. Qed.

Fixpoint counted (p : page) : Prop :=
  match p with
  | Leaf _ _ => True
  | Branch _ n l r => n = length (run l) /\ counted l /\ counted r
  end.

(* Outer None refuses the lookup. Only an authenticated out-of-range
   result may return Some None. Scan at most one bounded leaf. *)
Fixpoint seek (p : page) (i : nat) : option (option (Key * nat)) :=
  match p with
  | Leaf true rows => Some (nth_error (flat_map emit rows) i)
  | Branch true n l r => if i <? n then seek l i else seek r (i - n)
  | _ => None
  end.

Fixpoint path_ok (p : page) (i : nat) : bool :=
  match p with
  | Leaf ok _ => ok
  | Branch ok n l r => ok && (if i <? n then path_ok l i else path_ok r (i - n))
  end.

Theorem seek_exact p i : counted p ->
  seek p i = if path_ok p i then Some (nth_error (run p) i) else None.
Proof.
  revert i. induction p as [ok rows|ok n l IHl r IHr]; intros i Count;
    destruct ok; try reflexivity.
  destruct Count as [-> [L R]]. cbn [seek path_ok andb]. rewrite run_branch.
  destruct (i <? length (run l)) eqn:E.
  - apply Nat.ltb_lt in E. rewrite nth_error_app1 by exact E. now apply IHl.
  - apply Nat.ltb_ge in E. rewrite nth_error_app2 by exact E. now apply IHr.
Qed.

(* An edit may change how many rows precede the unchanged suffix. The
   suffix emits the same logical rows without rebasing its slot indices. *)
Theorem replace_range before changed after :
  skipn (length (run before) + length (run changed))
    (flat_map emit (flat before ++ flat changed ++ flat after)) = run after.
Proof.
  rewrite app_assoc, !flat_map_app. fold (run before) (run changed) (run after).
  rewrite <- length_app, skipn_app, skipn_all, Nat.sub_diag. reflexivity.
Qed.

Theorem receipt_is_not_in_the_run i v len digest g h : g <> h ->
  let a := Some (Ref i v len digest g) in
  let b := Some (Ref i v len digest h) in
  a <> b /\ emit a = emit b.
Proof. cbn. split; congruence. Qed.
End File.
End ChunkProjection.

Print Assumptions ChunkProjection.seek_exact.
Print Assumptions ChunkProjection.replace_range.
Print Assumptions ChunkProjection.receipt_is_not_in_the_run.
