(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat NArith Lia Strings.String Numbers.DecimalString.
Import ListNotations.
Local Open Scope string_scope.
Inductive kind := Dir | Executable | Data | ShellLink | Trailer.
Definition fixed : list (string*kind) :=
 [("bin",Dir);("dev",Dir);("mnt",Dir);("mod",Dir);("proc",Dir);("sys",Dir);
  ("init",Executable);("load-virtio",Data);("bin/busybox",Executable);("bin/sh",ShellLink);
  ("bin/check-readonly",Executable);("bin/open-missing",Executable);("bin/check-seek",Executable);("bin/check-sync",Executable);
  ("bin/check-access",Executable);("bin/check-dirsync",Executable);("bin/check-listxattr",Executable);
  ("bin/check-getxattr",Executable);("bin/check-statfs",Executable)].
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition modname i := "mod/"++digits i++".ko".
Definition modules n := List.map (fun k=>(modname (N.of_nat (S k)),Data)) (seq 0 n).
Definition manifest n := (fixed ++ modules n ++ [("TRAILER!!!",Trailer)])%list.
Theorem module_slot n k : k<n -> nth_error (manifest n) (List.length fixed+k) =
 Some (modname (N.of_nat (S k)),Data).
Proof. intro H;unfold manifest;rewrite nth_error_app2 by lia;replace (List.length fixed+k-List.length fixed) with k by lia.
 rewrite nth_error_app1 by (unfold modules;rewrite length_map,length_seq;lia).
 unfold modules;rewrite nth_error_map. rewrite nth_error_seq, (proj2 (Nat.ltb_lt k n) H). reflexivity. Qed.
Local Open Scope N_scope.
Definition mode k:N := match k with Dir=>16877 | Executable=>33261 | Data=>33188 | ShellLink=>41471 | Trailer=>0 end.
Inductive field := Inode | Mode | Links | Size | NameLen | Zero.
Definition fields := [Inode; Mode; Zero; Zero; Links; Zero; Size; Zero; Zero; Zero; Zero; NameLen; Zero].
Definition value ino k size namelen f :N := match f with Inode=>ino | Mode=>mode k | Links=>match k with Dir=>2 | _=>1 end | Size=>size | NameLen=>namelen | Zero=>0 end.
Definition header ino k size namelen := List.map (value ino k size namelen) fields.
Theorem frozen ino k s n : nth 2 (header ino k s n) 1=0 /\ nth 3 (header ino k s n) 1=0 /\ nth 5 (header ino k s n) 1=0. Proof. repeat split;reflexivity. Qed.
Definition pad n := (4-(n mod 4)) mod 4.
Theorem pad_exact n : pad n < 4 /\ (n+pad n) mod 4=0.
Proof. unfold pad;split;[apply N.mod_lt;lia|]. rewrite N.add_mod by lia. pose proof (N.mod_lt n 4 ltac:(lia)). destruct (n mod 4) as [|p];[reflexivity|]. destruct p as [p|p|];[destruct p|destruct p|];cbn in *;try reflexivity;lia. Qed.
(* Source metadata is not an input to a record, and records retain the supplied
   body bytes. The domain assumes stable payloads and lengths fitting newc. *)
Definition record (get:string->list N) ino (e:string*kind) :=
 let '(name,k):=e in let body := match k with Dir|Trailer=>[] | ShellLink=>[98;117;115;121;98;111;120] | _=>get name end in
 (name,header ino k (N.of_nat(List.length body)) (N.of_nat(S(String.length name))),body).
Theorem same_payloads a b ino e : (forall p,a p=b p) -> record a ino e=record b ino e.
Proof. intros H;destruct e as [p []];cbn;rewrite ?H;reflexivity. Qed.
Fixpoint records get ino es := match es with []=>[] | e::rest=>record get ino e::records get (ino+1) rest end.
Theorem archive_same a b count : (forall p,a p=b p) ->
 records a 1 (manifest count)=records b 1 (manifest count).
Proof. intro H;generalize (manifest count);intro es;generalize 1;induction es as [|e es IH];intro ino;cbn [records];[reflexivity|].
 rewrite (same_payloads a b ino e H),IH;reflexivity. Qed.
Definition q s := """"++s++"""".
Definition entry (e:string*kind) := "("++q(fst e)++", "++digits(mode(snd e))++")".
Definition pyfield f := match f with Inode=>"ino"|Mode=>"mode"|Links=>"links"|Size=>"size"|NameLen=>"namesize"|Zero=>"0" end.
Set Printing Width 4096.
Redirect "initrd-fixed" Eval vm_compute in ("FIXED = ("++String.concat ", " (List.map entry fixed)++")").
Redirect "initrd-header" Eval vm_compute in ("    return ("++String.concat ", " (List.map pyfield fields)++")").
