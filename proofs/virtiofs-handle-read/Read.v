(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
From TideGuest Require Import Handles.
Import ListNotations.
Local Open Scope N_scope.
Inductive guard := WrongOwner | Unsupported | WrongHandle.
Definition tests := [(WrongOwner,13);(Unsupported,95);(WrongHandle,9)].
Definition denied owner plain held g := match g with WrongOwner=>negb owner|Unsupported=>negb plain|WrongHandle=>negb held end.
Fixpoint first owner plain held xs : option N := match xs with []=>None|(g,e)::t=>if denied owner plain held g then Some e else first owner plain held t end.
Definition gate owner plain h node xs := first owner plain (match_node (find h xs) node) tests.
Theorem admission_exact o p h n xs : gate o p h n xs=None <-> o=true /\ p=true /\ find h xs=Some n.
Proof. unfold gate;destruct o,p;cbn;try (split; intuition discriminate). destruct (match_node (find h xs) n) eqn:E; cbn. apply release_match_exact in E;tauto. split;[discriminate|intros [_ [_ H]];rewrite H in E;cbn in E;rewrite N.eqb_refl in E;discriminate]. Qed.
(* FUSE_READ_LOCKOWNER marks an opaque token as present; it grants no lock
   or read permission. Optional POSIX locking is not negotiated here. *)
Definition allowed_read_bits := [0;2]%N.
Definition read_bits f := existsb (N.eqb f) allowed_read_bits.
Lemma bits_exact f : read_bits f=true <-> f=0 \/ f=2.
Proof. unfold read_bits,allowed_read_bits;cbn [existsb];rewrite !Bool.orb_true_iff,!N.eqb_eq;intuition discriminate. Qed.
Definition with_token owner bits file_flags (token:N) h n xs := gate owner (read_bits bits && (file_flags=?0)) h n xs.
Theorem token_no_authority o f flags token h n xs : with_token o f flags token h n xs=None <->
 o=true /\ (f=0 \/ f=2) /\ flags=0 /\ find h xs=Some n.
Proof. unfold with_token;rewrite admission_exact,andb_true_iff,bits_exact,N.eqb_eq;tauto. Qed.
Theorem tokens_equivalent o f flags a b h n xs : with_token o f flags a h n xs=with_token o f flags b h n xs. Proof. reflexivity. Qed.
Theorem released_handle_denied h n xs ys : release h n xs=(ys,true) -> gate true true h n ys=Some 9.
Proof. unfold release. destruct(find h xs) as [v|];[destruct(v=?n)|];try discriminate;intro E;inversion E;subst;unfold gate;rewrite removed;reflexivity. Qed.
Definition amount file_bytes offset requested := N.min requested (file_bytes-offset).
Theorem amount_bound bytes off req : amount bytes off req<=req. Proof. apply N.le_min_l. Qed.
Theorem eof_empty bytes off req : bytes<=off -> amount bytes off req=0. Proof. unfold amount;intros;lia. Qed.
Definition slice {A} (file:list A) offset requested := firstn (N.to_nat requested) (skipn (N.to_nat offset) file).
Theorem slice_exact {A} (file:list A) off req : List.length (slice file off req)=N.to_nat(amount (N.of_nat(List.length file)) off req).
Proof. unfold slice,amount. rewrite length_firstn,length_skipn,N2Nat.inj_min,N2Nat.inj_sub,Nat2N.id;reflexivity. Qed.
Theorem written_fits bytes off req cap : req=cap -> cap<=131072 -> 16+amount bytes off req<=131088.
Proof. pose proof (amount_bound bytes off req);lia. Qed.
Inductive op := Data | Header | Used | ReleaseIndex.
Definition writes n := List.app (if n=?0 then [] else [Data]) [Header;Used;ReleaseIndex].
Definition accept expected actual := expected=?actual.
Theorem no_partial_storage_read expected actual : accept expected actual=true <-> expected=actual. Proof. apply N.eqb_eq. Qed.
Theorem empty_no_data : ~In Data (writes 0). Proof. cbn;intuition discriminate. Qed.
Fixpoint attempts (ok:op->bool) xs := match xs with []=>[]|a::t=>a::(if ok a then attempts ok t else []) end.
Theorem publish_after_bytes n ok : n<>0 -> In ReleaseIndex (attempts ok (writes n)) -> ok Data=true /\ ok Header=true /\ ok Used=true.
Proof. intro H;unfold writes;rewrite (proj2 (N.eqb_neq _ _) H);cbn;destruct(ok Data),(ok Header),(ok Used);cbn;intuition discriminate. Qed.
Inductive expr := Size | FileBytes | Offset | Sub (a b:expr) | Min (a b:expr).
Fixpoint eval file_bytes offset size e := match e with Size=>size|FileBytes=>file_bytes|Offset=>offset|Sub a b=>eval file_bytes offset size a-eval file_bytes offset size b|Min a b=>N.min (eval file_bytes offset size a) (eval file_bytes offset size b) end.
Definition window := Min Size (Sub FileBytes Offset).
Theorem window_exact b o s : eval b o s window=amount b o s. Proof. reflexivity. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint(N.to_uint n).
Definition cond g := match g with WrongOwner=>"request_owner != owner"|Unsupported=>"!matches!(read_flags, "++String.concat " | " (List.map digits allowed_read_bits)++") || flags != 0"|WrongHandle=>"!held" end.
Fixpoint gates gs := match gs with []=>"{ None }" |(g,e)::t=>"if "++cond g++" { Some("++digits e++") } else "++gates t end.
Fixpoint emit e := match e with Size=>"u64::from(size)"|FileBytes=>"u64::from(file_bytes)"|Offset=>"offset"|Sub a b=>emit a++".saturating_sub("++emit b++")"|Min a b=>emit a++".min("++emit b++")" end.
Definition token a := match a with Data=>"out.body(&bytes)?;"|Header=>"out.header(written, errno)?;"|Used=>"used.element(written)?;"|ReleaseIndex=>"used.release()?;" end.
Definition publish n := "{ "++String.concat " " (List.map token (writes n))++" Ok(()) }".
Set Printing Width 1000.
Redirect "read-gate" Eval vm_compute in gates tests.
Redirect "read-window" Eval vm_compute in emit window.
Redirect "read-data" Eval vm_compute in publish 1.
Redirect "read-empty" Eval vm_compute in publish 0.
