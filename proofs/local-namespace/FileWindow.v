(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Lia.
Local Open Scope N_scope.
Definition amount file_bytes offset requested := N.min requested (file_bytes-offset).
Theorem amount_bound bytes off req : amount bytes off req<=req. Proof. apply N.le_min_l. Qed.
Theorem eof_empty bytes off req : bytes<=off -> amount bytes off req=0. Proof. unfold amount;intros;lia. Qed.
Definition slice {A} (file:list A) offset requested := firstn (N.to_nat requested) (skipn (N.to_nat offset) file).
Theorem slice_exact {A} (file:list A) off req : List.length (slice file off req)=N.to_nat(amount (N.of_nat(List.length file)) off req).
Proof. unfold slice,amount. rewrite length_firstn,length_skipn,N2Nat.inj_min,N2Nat.inj_sub,Nat2N.id;reflexivity. Qed.
Inductive expr := Size | FileBytes | Offset | Sub (a b:expr) | Min (a b:expr).
Fixpoint eval file_bytes offset size e := match e with Size=>size|FileBytes=>file_bytes|Offset=>offset|Sub a b=>eval file_bytes offset size a-eval file_bytes offset size b|Min a b=>N.min (eval file_bytes offset size a) (eval file_bytes offset size b) end.
Definition window := Min Size (Sub FileBytes Offset).
Theorem window_exact b o s : eval b o s window=amount b o s. Proof. reflexivity. Qed.
(* Only an observed pin supplies a length. None denotes failed verification,
   not a zero-length file. The data read is a separate fallible operation. *)
Inductive route := Fault | Empty | Fetch (count:N).
Definition classify n := if N.eqb n 0 then Empty else Fetch n.
Definition plan (verified:option N) off req := match verified with
 | None=>Fault | Some b=>classify (eval b off req window) end.
Theorem unverified_fault o r : plan None o r=Fault. Proof. reflexivity. Qed.
Theorem empty_exact b o r : plan (Some b) o r=Empty <-> r=0 \/ b<=o.
Proof. unfold plan,classify;rewrite window_exact;unfold amount;destruct (N.eqb_spec (N.min r (b-o)) 0);split;try discriminate;intuition lia. Qed.
Theorem fetch_within b o r n : plan (Some b) o r=Fetch n -> 0<n /\ n<=r /\ o+n<=b.
Proof. unfold plan,classify;rewrite window_exact;unfold amount;destruct (N.eqb_spec (N.min r (b-o)) 0);[discriminate|intros [= <-];lia]. Qed.
