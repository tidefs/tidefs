(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Lia.
Import ListNotations.
Local Open Scope bool_scope.

(* One already-open regular file on a writable carrier. Absence of a byte
   past EOF is distinct from a zero byte in the logical image. *)
Record file := File { eof : nat; contents : nat -> nat }.
Definition empty := File 0 (fun _ => 0).
Definition cell f i := if i <? eof f then contents f i else 0.
Definition read f i := if i <? eof f then Some (contents f i) else None.
Definition resize granted size f := if granted : bool then File size (cell f) else f.

(* Feed only the successfully committed prefix to this transition. Empty
   prefixes do not change length even when the requested offset is past EOF. *)
Definition write offset bytes f :=
  match bytes with
  | [] => f
  | _ :: _ => File (Nat.max (eof f) (offset + length bytes))
        (fun i => if (offset <=? i) && (i <? offset + length bytes)
                  then nth (i - offset) bytes 0 else cell f i)
  end.

Theorem resize_eof size f : eof (resize true size f) = size.
Proof. reflexivity. Qed.

Theorem read_eof f i : eof f <= i -> read f i = None.
Proof. intros H. unfold read. apply Nat.ltb_ge in H. now rewrite H. Qed.

Theorem resize_preserves_prefix f i size : i < eof f -> i < size ->
  read (resize true size f) i = read f i.
Proof.
  intros A B. unfold read. rewrite resize_eof.
  apply Nat.ltb_lt in B. rewrite B.
  change (Some (cell f i) = (if i <? eof f then Some (contents f i) else None)).
  unfold cell. apply Nat.ltb_lt in A. now rewrite A.
Qed.

Theorem resize_zeroes_growth f i size : eof f <= i -> i < size ->
  read (resize true size f) i = Some 0.
Proof.
  intros A B. unfold read. rewrite resize_eof.
  apply Nat.ltb_lt in B. rewrite B.
  change (Some (cell f i) = Some 0).
  unfold cell. apply Nat.ltb_ge in A. now rewrite A.
Qed.

Theorem resize_cannot_resurrect f i cut grow : cut <= i -> i < grow ->
  read (resize true grow (resize true cut f)) i = Some 0.
Proof. intros A B. apply resize_zeroes_growth; [now rewrite resize_eof|exact B]. Qed.

Theorem resize_refused f size : resize false size f = f.
Proof. reflexivity. Qed.

Theorem write_eof offset b bs f :
  eof (write offset (b :: bs) f) = Nat.max (eof f) (offset + length (b :: bs)).
Proof. reflexivity. Qed.

Theorem write_empty offset f : write offset [] f = f.
Proof. reflexivity. Qed.

Theorem write_committed_interval f offset bytes i :
  offset <= i < offset + length bytes ->
  read (write offset bytes f) i = Some (nth (i - offset) bytes 0).
Proof.
  destruct bytes as [|b bs]; [simpl; lia|]. intros [L R].
  assert (E: i < Nat.max (eof f) (offset + length (b :: bs))) by lia.
  apply Nat.leb_le in L. apply Nat.ltb_lt in R,E.
  change ((if i <? Nat.max (eof f) (offset + length (b :: bs))
           then Some (if (offset <=? i) && (i <? offset + length (b :: bs))
                      then nth (i - offset) (b :: bs) 0 else cell f i)
           else None) = Some (nth (i - offset) (b :: bs) 0)).
  now rewrite E,L,R.
Qed.

Theorem write_other_interval f offset bytes i :
  i < offset \/ offset + length bytes <= i ->
  i < eof (write offset bytes f) -> read (write offset bytes f) i = Some (cell f i).
Proof.
  intros O E. unfold read. apply Nat.ltb_lt in E. rewrite E.
  destruct bytes as [|b bs].
  - change ((i <? eof f) = true) in E. unfold cell. now rewrite E.
  - cbn [write contents]. destruct O as [L|R].
    + apply Nat.leb_gt in L. now rewrite L.
    + apply Nat.ltb_ge in R. rewrite R. now destruct (offset <=? i).
Qed.

Corollary sparse_write_gap f offset b bs i :
  eof f <= i < offset -> read (write offset (b :: bs) f) i = Some 0.
Proof.
  intros [A B]. rewrite write_other_interval; cycle 1.
  - now left.
  - rewrite write_eof. lia.
  - unfold cell. apply Nat.ltb_ge in A. now rewrite A.
Qed.

Inductive operation := Store (offset : nat) (bytes : list nat)
                     | SetLength (granted : bool) (size : nat).
Definition step f op := match op with
  | Store offset bytes => write offset bytes f
  | SetLength granted size => resize granted size f
  end.
Definition touches i op := match op with
  | Store offset bytes => offset <= i < offset + length bytes
  | SetLength _ _ => False
  end.

Lemma cell_from_read f i : cell f i = match read f i with
  | Some b => b | None => 0 end.
Proof. unfold read, cell. now destruct (i <? eof f). Qed.

Lemma untouched_write f i offset bytes :
  ~ touches i (Store offset bytes) -> cell f i = 0 ->
  cell (write offset bytes f) i = 0.
Proof.
  cbn [touches]. intros O Z.
  destruct (Nat.lt_ge_cases i (eof (write offset bytes f))) as [E|E].
  - rewrite cell_from_read, write_other_interval by lia. exact Z.
  - rewrite cell_from_read, read_eof by exact E. reflexivity.
Qed.

Lemma untouched_resize f i granted size : cell f i = 0 -> cell (resize granted size f) i = 0.
Proof.
  intros Z. destruct granted; [|exact Z].
  change ((if i <? size then cell f i else 0) = 0).
  now destruct (i <? size).
Qed.

Theorem untouched_stays_zero ops f i :
  Forall (fun op => ~ touches i op) ops -> cell f i = 0 ->
  cell (fold_left step ops f) i = 0.
Proof.
  intros H. revert f. induction H as [|op ops O _ IH]; intros f Z; [exact Z|].
  cbn [fold_left]. apply IH. destruct op; cbn [step].
  - now apply untouched_write.
  - now apply untouched_resize.
Qed.

(* Any discarded byte remains zero after an arbitrary continuation unless a
   successful write in that continuation actually commits a byte there. *)
Theorem discarded_byte_stays_zero f ops i cut : cut <= i ->
  Forall (fun op => ~ touches i op) ops ->
  i < eof (fold_left step ops (resize true cut f)) ->
  read (fold_left step ops (resize true cut f)) i = Some 0.
Proof.
  intros A O B.
  assert (Z: cell (resize true cut f) i = 0).
  { rewrite cell_from_read, read_eof; [reflexivity|now rewrite resize_eof]. }
  pose proof (untouched_stays_zero ops _ i O Z) as H.
  unfold read. apply Nat.ltb_lt in B. rewrite B.
  unfold cell in H. rewrite B in H. now rewrite H.
Qed.

Definition match_byte f i b := match read f i with
  | Some expected => Nat.eqb expected b
  | None => false
  end.

Theorem match_byte_exact f i b : match_byte f i b = true <-> read f i = Some b.
Proof.
  unfold match_byte. destruct (read f i); [rewrite Nat.eqb_eq; split; congruence|split; discriminate].
Qed.

(* A successful write past a shrunk EOF preserves the retained prefix,
   zeroes the gap and reads back the new extent. This is the logical byte
   image for both buffered and direct reads; transport is not modeled. *)
Theorem write_after_shrink f cut offset b bs : cut <= eof f -> cut <= offset ->
  let after := write offset (b :: bs) (resize true cut f) in
  eof after = offset + length (b :: bs) /\
  (forall i, i < cut -> read after i = read f i) /\
  (forall i, cut <= i < offset -> read after i = Some 0) /\
  (forall i, offset <= i < offset + length (b :: bs) ->
    read after i = Some (nth (i - offset) (b :: bs) 0)).
Proof.
  intros Hcut Hoff. cbv zeta.
  assert (E: eof (write offset (b :: bs) (resize true cut f)) = offset + length (b :: bs)).
  { rewrite write_eof, resize_eof. apply Nat.max_r. simpl. lia. }
  repeat split; try exact E.
  - intros i Hi. rewrite write_other_interval by (first [left; lia | rewrite E; simpl; lia]).
    rewrite cell_from_read, resize_preserves_prefix by lia.
    unfold read. now rewrite (proj2 (Nat.ltb_lt i (eof f)) ltac:(lia)).
  - intros i Hi. apply sparse_write_gap. now rewrite resize_eof.
  - intros i Hi. now apply write_committed_interval.
Qed.

Print Assumptions write_after_shrink.
