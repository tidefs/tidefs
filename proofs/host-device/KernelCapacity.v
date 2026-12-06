(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Lia Bool List.
Require RuntimeByteSpan.
Local Open Scope N_scope.
(* sysfs size and ublk descriptor addresses count 512-byte sectors. The
   logical block size constrains a request, never the number of bytes. *)
Definition sector := 512.
Definition total sectors := sectors*sector.
Definition unit logical := logical/sector.
Inductive alignment_gate := Minimum | SectorMultiple | StartAligned | CountAligned.
Definition gates := (Minimum :: SectorMultiple :: StartAligned :: CountAligned :: nil)%list.
Definition check logical start count g := match g with
 | Minimum=>sector<=?logical | SectorMultiple=>logical mod sector=?0
 | StartAligned=> start mod unit logical=?0 | CountAligned=>count mod unit logical=?0 end.
Definition aligned logical start count := forallb (check logical start count) gates.
Lemma aligned_exact l s n : aligned l s n=true <-> sector<=l /\ l mod sector=0 /\ s mod unit l=0 /\ n mod unit l=0.
Proof. unfold aligned,gates;cbn [forallb check];rewrite !andb_true_iff,N.leb_le,!N.eqb_eq;tauto. Qed.
Lemma whole l s n : aligned l s n=true -> (s/unit l)*l=total s /\ (n/unit l)*l=total n.
Proof. intro H;apply aligned_exact in H as [A [B [C D]]].
 assert (NZ:sector<>0) by discriminate.
 pose proof (proj2 (N.div_exact l sector NZ) B) as E;fold (unit l) in E.
 assert (U:unit l<>0) by (intro Z;rewrite Z,N.mul_0_r in E; unfold sector in A;lia).
 pose proof (proj2 (N.div_exact _ _ U) C);pose proof (proj2 (N.div_exact _ _ U) D);unfold total;split;nia. Qed.
Lemma total_fits n : n<2^64 -> total n<2^128.
Proof. unfold total,sector;change (n<18446744073709551616 -> n*512<340282366920938463463374607431768211456);lia. Qed.
Lemma mib_exact n : total n/1048576=n/2048.
Proof. unfold total,sector;replace 1048576 with (512*2048) by reflexivity;rewrite <-N.div_div,N.div_mul;discriminate || reflexivity. Qed.
Definition admits l cap s n := aligned l s n && (s+n<=?cap) &&
 match RuntimeByteSpan.span s n (total n) with Some _=>true | None=>false end.
Theorem admits_exact l cap s n : admits l cap s n=true <-> aligned l s n=true /\ n<>0 /\ total (s+n)<=RuntimeByteSpan.limit /\ total(s+n)<=total cap.
Proof. unfold admits;rewrite !andb_true_iff,N.leb_le.
 assert (E:total(s+n)<=total cap <-> s+n<=cap) by (unfold total,sector;lia).
 destruct (RuntimeByteSpan.span s n (total n)) as [[a b]|] eqn:H.
 - apply RuntimeByteSpan.span_exact in H as [Z [L _]];change (total(s+n)<=RuntimeByteSpan.limit) in L;intuition.
 - split;[intuition discriminate|intros [_ [Z [L _]]]].
   assert (P:RuntimeByteSpan.span s n (total n)=Some(total s,total n)) by (apply RuntimeByteSpan.span_exact;change (n<>0 /\ total(s+n)<=RuntimeByteSpan.limit /\ total n<=total n /\ total s=total s /\ total n=total n);intuition lia). congruence. Qed.
