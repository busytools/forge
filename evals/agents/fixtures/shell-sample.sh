#!/usr/bin/env bash
set -e

DIR=$1
rm -rf $DIR/build
for file in $(ls $DIR/*.txt); do
  cat $file >> $DIR/all.txt
done
