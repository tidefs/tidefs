(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import SparseTruncate ByteRanges.
Import ListNotations.
Set Warnings "-abstract-large-number".

(* 056/057: file data and namespace have separate receipts. A link edit
   and a second file's fsync cannot replace the first inode's image. *)
Record saved := Saved { payload : file; alias_present : bool; other_saved : bool }.
Definition file_receipt f s := Saved f (alias_present s) (other_saved s).
Definition add_alias s := Saved (payload s) true (other_saved s).
Definition other_receipt s := Saved (payload s) (alias_present s) true.
Theorem other_fsync_keeps_the_acknowledged_file old acknowledged i :
  read (payload (other_receipt (add_alias (file_receipt acknowledged old)))) i =
  read acknowledged i.
Proof. reflexivity. Qed.
Theorem hardlink_edit_does_not_change_acknowledged_eof old acknowledged :
  eof (payload (other_receipt (add_alias (file_receipt acknowledged old)))) = eof acknowledged.
Proof. reflexivity. Qed.

(* 059: an acknowledged keep-size punch exposes zeros at exactly the
   union of the punched intervals, not a dropped page or a stale byte. *)
Definition punched := [(8000,4096);(15000,100)].
Definition solid n b := File n (fun _ => b).
(* 090: persist the link before the second file receipt. Both names now
   designate the same enlarged inode, not two separately saved images. *)
Definition linked_extension n first second :=
  let initial := solid n first in
  file_receipt (write_run n n second initial)
               (add_alias (Saved initial false false)).

Theorem linked_extension_reopens_with_both_runs n first second i :
  0 < n ->
  alias_present (linked_extension n first second) = true /\
  read (payload (linked_extension n first second)) i =
  if i <? n then Some first else if i <? n + n then Some second else None.
Proof.
  intro H. split; [reflexivity |].
  unfold linked_extension; cbn [file_receipt payload].
  rewrite write_run_reads by exact H.
  unfold solid, contains, cell; cbn [eof contents].
  rewrite (Nat.max_r n (n + n)) by lia.
  destruct (i <? n) eqn:L.
  - apply Nat.ltb_lt in L.
    rewrite (proj2 (Nat.leb_gt n i)) by lia.
    rewrite (proj2 (Nat.ltb_lt i (n + n))) by lia.
    reflexivity.
  - apply Nat.ltb_ge in L.
    rewrite (proj2 (Nat.leb_le n i)) by lia.
    now destruct (i <? n + n).
Qed.

Print Assumptions linked_extension_reopens_with_both_runs.

(* 098: the final resize lands before the distant run. This models the
   selected image after clean close, not the dirty-cache or fsync path. *)
Definition truncate_into_hole initial remote len cut first second :=
  resize true cut (write_run remote len second (solid initial first)).

Theorem truncate_into_hole_keeps_prefix_and_zeroes_gap initial remote len cut first second i :
  initial <= cut <= remote -> 0 < len ->
  read (truncate_into_hole initial remote len cut first second) i =
  if i <? cut then Some (if i <? initial then first else 0) else None.
Proof.
  intros [L R] H. unfold truncate_into_hole.
  destruct (i <? cut) eqn:E.
  - apply Nat.ltb_lt in E.
    rewrite resize_preserves_prefix by
      (try exact E; unfold write_run; rewrite (proj2 (Nat.eqb_neq len 0)) by lia;
       cbn [paint eof]; lia).
    rewrite write_run_reads by exact H.
    unfold contains, solid, cell; cbn [eof contents].
    rewrite (proj2 (Nat.leb_gt remote i)) by lia.
    rewrite (proj2 (Nat.ltb_lt i (Nat.max initial (remote + len)))) by lia.
    now destruct (i <? initial).
  - apply Nat.ltb_ge in E. apply read_eof. now rewrite resize_eof.
Qed.

Print Assumptions truncate_into_hole_keeps_prefix_and_zeroes_gap.

(* 101: the caller has received the file sync for the new size and map.
   Reopen then selects that saved logical image, not the pre-shrink bytes. *)
Definition regrowth_receipt cut grow original :=
  file_receipt (resize true grow (resize true cut original)) (Saved original false false).

Theorem regrowth_receipt_exact cut grow original i :
  cut <= eof original -> cut <= grow ->
  read (payload (regrowth_receipt cut grow original)) i =
  if i <? grow then Some (if i <? cut then contents original i else 0) else None.
Proof.
  intros Original Grown. unfold regrowth_receipt; cbn [file_receipt payload].
  destruct (i <? grow) eqn:F.
  - apply Nat.ltb_lt in F. destruct (i <? cut) eqn:C.
    + apply Nat.ltb_lt in C. rewrite !resize_preserves_prefix by (try rewrite resize_eof; lia).
      unfold read. rewrite (proj2 (Nat.ltb_lt i (eof original))) by lia. reflexivity.
    + apply Nat.ltb_ge in C. now apply resize_cannot_resurrect.
  - apply Nat.ltb_ge in F. apply read_eof. now rewrite resize_eof.
Qed.

Print Assumptions regrowth_receipt_exact.

Definition regrowth_fixture bar :=
  if bar : bool then
    payload (regrowth_receipt 0 259072 (write_run 65536 62464 255 (solid 65536 238)))
  else
    payload (regrowth_receipt 65536 128000 (write_run 65536 62464 187 (solid 65536 170))).

Definition expected row : file :=
  match row with
  | 56 => solid 4096 170
  | 57 => write_run 8192 4096 204 (solid 8192 170)
  | 90 => payload (linked_extension 32768 170 187)
  | 98 => truncate_into_hole 131072 262144 32768 163840 170 187
  | _ => zero_all punched (solid 16384 34)
  end.
Theorem punched_bytes_at i :
  read (expected 59) i =
  if i <? 16384 then
    Some (if contains 8000 4096 i || contains 15000 100 i then 0 else 34)
  else None.
Proof.
  cbn [expected].
  rewrite zero_all_reads. cbn [punched existsb fst snd]. rewrite orb_false_r.
  unfold read, solid; cbn [contents eof].
  now destruct (i <? 16384), (contains 8000 4096 i || contains 15000 100 i).
Qed.

(* Checked against complete payload and EOF; the caller checks names,
   inode identity and timestamps at the mounted boundary. *)
Fixpoint image_at f i (bytes : list nat) :=
  match bytes with
  | [] => eof f =? i
  | b :: rest =>
      match read f i with
      | Some x => (x =? b) && image_at f (S i) rest
      | None => false
      end
  end.
Theorem image_at_exact f i bytes : image_at f i bytes = true <->
  i + length bytes = eof f /\
  forall j b, nth_error bytes j = Some b -> read f (i+j) = Some b.
Proof.
  revert i; induction bytes as [|x xs IH]; intro i.
  - cbn [image_at length]. rewrite Nat.eqb_eq, Nat.add_0_r. split.
    + intros E; split; [symmetry; exact E|now intros [|j] b].
    + intros [E _]; symmetry; exact E.
  - cbn [image_at length]. destruct (read f i) as [got|] eqn:R.
    + rewrite andb_true_iff, Nat.eqb_eq, IH. split.
      * intros [-> [E H]]; split; [lia|]. intros [|j] b B.
        -- cbn in B; rewrite Nat.add_0_r, R; exact B.
        -- replace (i + S j) with (S i + j) by lia; now apply H.
      * intros [E H]; specialize (H 0 x eq_refl) as Z.
        rewrite Nat.add_0_r, R in Z; inversion Z. split; [reflexivity|].
        split; [lia|]. intros j b B. replace (S i+j) with (i+S j) by lia. now apply (H (S j)).
    + split; [discriminate|]. intros [_ H]. specialize (H 0 x eq_refl).
      now rewrite Nat.add_0_r, R in H.
Qed.
