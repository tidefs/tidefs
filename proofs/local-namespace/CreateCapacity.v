(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Lia.
Require ReadOnlyDirectory Leaf.
Lemma linked_count parent ds ir : LinkedRows.gate parent ds ir=true -> length ir <= length ds.
Proof. intro G;apply LinkedRows.linked_exact in G as (U&_&Each).
 rewrite <-(length_map NamespacePath.ino ir), <-(length_map NamespacePath.birth ds).
 apply NoDup_incl_length;auto. intros n I;apply in_map_iff in I as (r&<-&I);destruct (Each _ I) as (d&D&K);apply in_map_iff;exists d;auto. Qed.
Lemma verified_count hash disk ctx size id rec f : FileBirth.part_at hash disk ctx size id rec=Some f -> length (FileBirth.ir f)<= length (DirectoryObservation.bindings f).
Proof. intro F;unfold DirectoryObservation.bindings,FileBirth.names;rewrite length_map;eapply linked_count;exact (ReadOnlyDirectory.linked hash ctx size id disk rec f F). Qed.
Definition name_max := Leaf.limit 4032 272.
Definition inode_max := Leaf.limit 4032 72.
Example limits : name_max=14 /\ inode_max=55.
Proof. vm_compute;auto. Qed.
Theorem full_iff_names hash disk ctx size id rec f : FileBirth.part_at hash disk ctx size id rec=Some f ->
 (name_max<=length (DirectoryObservation.bindings f) \/ inode_max<=length (FileBirth.ir f)) <-> name_max<=length (DirectoryObservation.bindings f).
Proof. intro F;pose proof (verified_count _ _ _ _ _ _ _ F) as K;destruct limits as [N I];rewrite N,I;lia. Qed.
