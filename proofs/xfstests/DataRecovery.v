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
Definition expected row : file :=
  match row with
  | 56 => solid 4096 170
  | 57 => write_run 8192 4096 204 (solid 8192 170)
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
